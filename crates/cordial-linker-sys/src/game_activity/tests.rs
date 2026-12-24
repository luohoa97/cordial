use super::*;

extern "C" {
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

/// The fifteen values arriving in the slots they were sent to, with
/// C++ naming the members on its side and Rust naming them again on
/// this one. That is what makes the two layouts have to agree: a test
/// that handed a Rust-built struct to `cordial_textbox_focused` and
/// read it back passes with the mirror shifted by a field, because
/// nothing between the two ever looks inside.
///
/// Every value is distinct so a drift of one slot cannot land on an
/// equal number and go unseen.
///
/// This says nothing about which slot means what — that is the engine's
/// to answer, not this crate's.
///
/// One test rather than several: the focused box is process-wide state,
/// and the test harness runs tests on threads, so two of these would
/// race each other into an intermittent failure of exactly the kind
/// this repository has already spent time chasing.
#[test]
fn textbox_info_arrives_slot_for_slot() {
    let text = CString::new("hello").expect("no interior NUL");
    // SAFETY: `text` outlives the call, which only reads it.
    unsafe {
        cordial_textbox_test_focus(42, text.as_ptr(), 1.5, 2.5, 3.5, 4.5, 5.5, 1, 6, 7, 8, 9, 10, 11, 0, 1, 1)
    };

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

    // A focus the engine supplied no spec for reports none rather than
    // a zeroed box, and does not resurrect the previous box's numbers.
    // Nothing has run `NativeTextBoxInfo.<init>` in this process, so
    // the last-built fallback is empty too.
    // SAFETY: `text` outlives the call; a null spec is the documented
    // "the engine gave us nothing" case.
    unsafe { cordial_textbox_focused(7, text.as_ptr(), std::ptr::null()) };
    assert_eq!(focused_textbox(), Some(7));
    assert_eq!(focused_textbox_info(), None);

    // SAFETY: no arguments.
    unsafe { cordial_textbox_blurred() };
}
