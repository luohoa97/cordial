use super::*;

unsafe extern "C" {
    fn cordial_textbox_focused(handle: i64, text: *const c_char, info: *const RawTextBoxInfo);
    fn cordial_textbox_blurred();
    #[allow(clippy::too_many_arguments)]
    fn cordial_textbox_test_focus(
        handle: i64,
        text: *const c_char,
        f0: f32,
        f1: f32,
        f2: f32,
        f3: f32,
        f4: f32,
        multiline: c_int,
        x_alignment: c_int,
        y_alignment: c_int,
        text_color: c_int,
        font: c_int,
        text_input_type: c_int,
        return_key_type: c_int,
        manual_focus_release: c_int,
        text_wrapped: c_int,
        z14: c_int,
    );
}

/// The fifteen values arrive in the slots they were sent to. C++ names the
/// members on its side and Rust again on this one, so a shifted mirror fails; a
/// round trip of a Rust-built struct would pass with it shifted. Every value is
/// distinct so a one-slot drift cannot go unseen. It says nothing about what a
/// slot means.
///
/// One test, not several: the focused box is process-wide state and tests run on
/// threads.
#[test]
fn textbox_info_arrives_slot_for_slot() {
    let text = CString::new("hello").expect("no interior NUL");
    // SAFETY: `text` outlives the call, which only reads it.
    unsafe { cordial_textbox_test_focus(42, text.as_ptr(), 1.5, 2.5, 3.5, 4.5, 5.5, 1, 6, 7, 8, 9, 10, 11, 0, 1, 1) };

    assert_eq!(focused_textbox(), Some(42));
    assert_eq!(
        focused_textbox_info(),
        Some(RawTextBoxInfo {
            x: 1.5,
            y: 2.5,
            width: 3.5,
            height: 4.5,
            font_size: 5.5,
            multiline: 1,
            x_alignment: 6,
            y_alignment: 7,
            text_color: 8,
            font: 9,
            text_input_type: 10,
            return_key_type: 11,
            manual_focus_release: 0,
            text_wrapped: 1,
            z14: 1,
        })
    );

    // SAFETY: no arguments; clears the global the assertions above set.
    unsafe { cordial_textbox_blurred() };
    assert_eq!(focused_textbox(), None);
    // Blur has to drop the spec too, or a caller keeps an editor up
    // over a box that no longer has focus.
    assert_eq!(focused_textbox_info(), None);

    // A focus with no spec from the engine reports none, not a zeroed box or the
    // previous box's numbers. Nothing here has run `NativeTextBoxInfo.<init>`,
    // so the last-built fallback is empty too.
    // SAFETY: `text` outlives the call; a null spec is the documented
    // "the engine gave us nothing" case.
    unsafe { cordial_textbox_focused(7, text.as_ptr(), std::ptr::null()) };
    assert_eq!(focused_textbox(), Some(7));
    assert_eq!(focused_textbox_info(), None);

    // The editor is seeded from this and sends the whole field back on the
    // next keystroke, so a short read deletes the rest of the box.
    let long = "é".repeat(3000);
    let text = CString::new(long.as_str()).expect("no interior NUL");
    // SAFETY: as above.
    unsafe { cordial_textbox_focused(7, text.as_ptr(), std::ptr::null()) };
    let read = textbox_text();
    assert!(read == long, "{} of {} bytes came back", read.len(), long.len());

    // SAFETY: no arguments.
    unsafe { cordial_textbox_blurred() };
}

/// The engine passes `onExperienceStop` milliseconds. Six sessions' logged
/// values each matched the time from start to stop times a thousand.
#[test]
fn experience_stop_is_logged_in_seconds() {
    unsafe extern "C" {
        fn cordial_test_experience_stop(milliseconds: f64);
    }
    // SAFETY: the seam takes a plain number.
    unsafe { cordial_test_experience_stop(49000.811) };
    crate::log_stubs::LAST.with_borrow(|line| assert_eq!(line, "experience stop (49.001 s)"));
}
