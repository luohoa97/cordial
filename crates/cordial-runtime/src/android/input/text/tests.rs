use super::super::trace::{pump_gap_is_a_stall, pump_phase_sentence};
use super::*;

/// Enter belongs to the editor on a multi-line box always, on a single-line
/// box only when the engine can be told about it, and never with no box.
#[test]
fn enter_goes_to_the_editor_only_where_something_can_act_on_it() {
    // (evdev, box focused, multiline, native present)
    assert!(enter_belongs_to_editor(28, true, true, false));
    assert!(enter_belongs_to_editor(96, true, true, true));
    assert!(enter_belongs_to_editor(28, true, false, true));
    // A game's own box sends its final text after the return call; a box that
    // releases its own focus (the sign-in fields) does not.
    assert!(!pump_gap_is_a_stall(999, 120_000, true));
    assert!(pump_gap_is_a_stall(1000, 120_000, false));
    assert!(!pump_gap_is_a_stall(30_000, 20_000, false), "loading the engine is not a stall");
    assert!(pump_gap_is_a_stall(1000, 20_000, true), "a join can be seconds after the start");
    let inside = pump_phase_sentence(3057, 3051, 3055);
    assert!(inside.contains("ran for 3055 ms (3051 ms of that in GTK's main loop)"), "{inside}");
    assert!(inside.contains("so 2 ms of the gap were outside"), "{inside}");
    let outside = pump_phase_sentence(3020, 0, 1);
    assert!(outside.contains("so 3019 ms of the gap were outside"), "{outside}");
    assert!(finish_text_after_return(Some(0), true));
    assert!(finish_text_after_return(None, true));
    assert!(!finish_text_after_return(Some(1), true), "the box releases its own focus");
    assert!(!finish_text_after_return(Some(0), false), "the control switch");
    assert!(!enter_belongs_to_editor(28, true, false, false), "no native: the raw key is all there is");
    assert!(!enter_belongs_to_editor(28, false, true, true), "no box, no editor");
    assert!(!enter_belongs_to_editor(30, true, true, true), "only Enter");
}

fn at(ms: u64, base: std::time::Instant) -> std::time::Instant {
    base + std::time::Duration::from_millis(ms)
}

/// The reflection of a keystroke is recognised once, and only once.
#[test]
fn an_echo_of_what_was_sent_is_recognised_exactly_once() {
    let t0 = std::time::Instant::now();
    let mut g = EchoGuard::default();
    g.note_sent("ok", t0);
    assert!(g.consume_echo("ok", at(20, t0)));
    assert!(!g.consume_echo("ok", at(30, t0)), "an echo is used up by the first match");
}

/// "o" comes back after "ok" was typed: still an echo, and it must not be
/// applied, or the box goes back a keystroke.
#[test]
fn a_stale_echo_of_an_earlier_keystroke_is_still_an_echo() {
    let t0 = std::time::Instant::now();
    let mut g = EchoGuard::default();
    g.note_sent("o", t0);
    g.note_sent("ok", at(60, t0));
    assert!(g.consume_echo("o", at(90, t0)));
    assert!(g.consume_echo("ok", at(100, t0)));
}

/// Matching the newer echo retires the older one, which was coalesced away
/// and would otherwise sit there to eat a genuine push.
#[test]
fn a_newer_echo_retires_older_unreturned_ones() {
    let t0 = std::time::Instant::now();
    let mut g = EchoGuard::default();
    g.note_sent("o", t0);
    g.note_sent("ok", at(60, t0));
    assert!(g.consume_echo("ok", at(90, t0)));
    assert!(!g.consume_echo("o", at(95, t0)));
}

/// The chat-box case: "" was sent by backspacing a moment ago, and the engine
/// clearing the box after Enter is the same string. Genuine only once the
/// entry has expired.
#[test]
fn a_push_equal_to_an_old_send_is_genuine_once_the_entry_expires() {
    let t0 = std::time::Instant::now();
    let mut g = EchoGuard::default();
    g.note_sent("", t0);
    assert!(!g.consume_echo("x", at(10, t0)), "text never sent is never an echo");
    assert!(!g.consume_echo("", at(1500, t0)), "expired entries do not match");
}

#[test]
fn the_guard_is_bounded_and_drops_the_oldest() {
    let t0 = std::time::Instant::now();
    let mut g = EchoGuard::default();
    for i in 0..(ECHO_CAPACITY + 3) {
        g.note_sent(&i.to_string(), at(i as u64, t0));
    }
    assert!(!g.consume_echo("0", at(50, t0)));
    assert!(g.consume_echo(&(ECHO_CAPACITY + 2).to_string(), at(50, t0)));
}

#[test]
fn a_caret_move_that_resends_identical_text_takes_one_entry() {
    let t0 = std::time::Instant::now();
    let mut g = EchoGuard::default();
    for i in 0..20 {
        g.note_sent("same", at(i, t0));
    }
    g.note_sent("other", at(30, t0));
    assert!(g.consume_echo("same", at(40, t0)));
}

#[test]
fn the_caret_follows_text_it_was_at_the_end_of() {
    assert_eq!(caret_after_engine_text("ok", 2, "okay"), 4);
}

#[test]
fn a_mid_text_caret_survives_a_pure_extension() {
    assert_eq!(caret_after_engine_text("ab", 1, "abc"), 1);
}

#[test]
fn a_rewrite_puts_the_caret_at_the_end_in_characters() {
    // The chat box emptied by sending.
    assert_eq!(caret_after_engine_text("ok", 2, ""), 0);
    // A different string: the old position means nothing in it.
    assert_eq!(caret_after_engine_text("abc", 1, "xy"), 2);
    // Characters, not bytes.
    assert_eq!(caret_after_engine_text("a", 0, "h\u{e9}llo"), 5);
    // Shrinking never leaves the caret past the end.
    assert_eq!(caret_after_engine_text("abcdef", 5, "ab"), 2);
}

// -------------------------------------------------- devctl paste/settext
//
// Against `compose_replacement` with a throwaway `TextField`.

#[test]
fn devctl_settext_clears_before_inserting() {
    // Unlike `paste`, `settext` throws away what was there whatever the
    // caret's position was -- it is a replace, not an edit at a point.
    let mut f = TextField::new();
    f.seed("old content".into());
    f.move_caret(Caret::Home);
    compose_replacement(&mut f, "new", true, 1 << 20).unwrap();
    assert_eq!(f.text, "new");
    assert_eq!(f.caret, 3);
    compose_replacement(&mut f, "", true, 1 << 20).unwrap();
    assert_eq!((f.text.as_str(), f.caret), ("", 0), "no text empties the field");
}

#[test]
fn devctl_paste_inserts_at_the_caret_without_clearing() {
    // The rest of the field survives -- this is Ctrl+V's semantics, not
    // select-all's.
    let mut f = TextField::new();
    f.seed("hello".into());
    f.move_caret(Caret::Home);
    f.move_caret(Caret::Right);
    f.move_caret(Caret::Right); // caret between "he" and "llo"
    compose_replacement(&mut f, "XY", false, 1 << 20).unwrap();
    assert_eq!(f.text, "heXYllo");
    assert_eq!(f.caret, 4);
}

#[test]
fn devctl_replace_rejects_a_payload_over_the_limit() {
    let mut f = TextField::new();
    let err = compose_replacement(&mut f, "toolong", false, 3).unwrap_err();
    assert!(err.contains("7 bytes"), "error should name the size it saw: {err}");
    assert_eq!(f.text, "", "a rejected payload must not touch the field");
}

#[test]
fn devctl_replace_flattens_control_characters_but_keeps_newlines() {
    // Unlike the single-line clipboard path a newline survives here, and a
    // tab becomes a space. See `flatten_for_field`.
    let mut f = TextField::new();
    compose_replacement(&mut f, "a\nb\tc\r\nd", false, 1 << 20).unwrap();
    assert_eq!(f.text, "a\nb c\nd", "CRLF should collapse to one LF, not two lines");
}

#[test]
fn a_caret_edits_where_it_is_not_at_the_end() {
    // Pinning the caret to the end of what is sent broke arrows and clicking
    // into the middle of a field.
    let mut f = TextField::new();
    f.seed("hello".into());
    assert_eq!(f.caret, 5);
    assert!(f.move_caret(Caret::Home));
    assert_eq!(f.caret, 0);
    f.insert("say ");
    assert_eq!(f.text, "say hello");
    assert_eq!(f.caret, 4);
}

#[test]
fn backspace_and_delete_are_not_the_same_key() {
    // Backspace removes before the caret, Delete at it. Treating Delete as
    // backspace loses the character on the wrong side of the cursor, which
    // is the sort of bug people describe as "it eats my text".
    let mut f = TextField::new();
    f.seed("abc".into());
    f.move_caret(Caret::Home);
    assert!(!f.backspace()); // nothing before the caret
    assert!(f.delete());
    assert_eq!(f.text, "bc");
    assert_eq!(f.caret, 0);
    f.move_caret(Caret::End);
    assert!(f.backspace());
    assert_eq!(f.text, "b");
}

#[test]
fn the_caret_is_counted_in_characters_not_bytes() {
    // The engine is told a character offset. Counting bytes puts the caret
    // mid-codepoint for any non-ASCII input and slices a String there, which
    // panics rather than misbehaving quietly.
    let mut f = TextField::new();
    f.seed("héllo".into());
    assert_eq!(f.caret, 5);
    f.move_caret(Caret::Home);
    f.move_caret(Caret::Right);
    f.move_caret(Caret::Right);
    assert_eq!(f.caret, 2);
    f.insert("X");
    assert_eq!(f.text, "héXllo");
}

#[test]
fn a_caret_move_that_goes_nowhere_reports_no_change() {
    // Left at position zero must not resend identical state; the engine
    // would redraw the field on every held arrow key for nothing.
    let mut f = TextField::new();
    f.seed("ab".into());
    f.move_caret(Caret::Home);
    assert!(!f.move_caret(Caret::Left));
    assert!(f.move_caret(Caret::Right));
    f.move_caret(Caret::End);
    assert!(!f.move_caret(Caret::Right));
}

#[test]
fn delete_surrounding_counts_bytes_not_chars() {
    // "café" is 4 chars but 5 bytes (é is 2 bytes in UTF-8). An IME asking
    // to delete 2 bytes before the caret means "delete é", not "delete fé"
    // — treating the count as chars would delete one codepoint too many.
    let mut f = TextField::new();
    f.seed("café".into());
    assert_eq!(f.caret, 4);
    assert!(f.delete_surrounding(2, 0));
    assert_eq!(f.text, "caf");
    assert_eq!(f.caret, 3);
}

#[test]
fn delete_surrounding_deletes_both_sides_of_the_caret() {
    // set_surrounding_text/delete_surrounding_text lets an IME correct
    // text on either side of where composition is happening, not only
    // backspace-style before the caret.
    let mut f = TextField::new();
    f.seed("hello world".into());
    f.move_caret(Caret::Home);
    for _ in 0..6 {
        f.move_caret(Caret::Right);
    }
    assert_eq!(f.caret, 6); // caret sits just before "world"
    assert!(f.delete_surrounding(6, 2));
    assert_eq!(f.text, "rld");
    assert_eq!(f.caret, 0);
}

#[test]
fn delete_surrounding_clamps_to_a_char_boundary_rather_than_panicking() {
    // A byte count landing mid-codepoint must not slice the string there.
    let mut f = TextField::new();
    f.seed("café".into()); // caret at 4 chars = byte 5 (é is 2 bytes)
                           // Asking for 1 byte lands inside é. The clamp moves to the next
                           // boundary, the caret itself, so deleting nothing is correct.
    assert!(!f.delete_surrounding(1, 0));
    assert_eq!(f.text, "café");
}

#[test]
fn a_reported_snapshot_does_not_require_a_change_to_reflect_state() {
    // The preedit splice needs the state even when nothing has been typed.
    let mut f = TextField::new();
    f.seed("draft".into());
    assert_eq!((f.text.clone(), f.caret as i32), ("draft".to_string(), 5));
}
