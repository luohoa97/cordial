#pragma once

// Which text box the engine has focus in, learned from
// `NativeGLJavaInterface::showKeyboard` and needed by `nativePassText`. Written
// from the engine's thread, read from the input thread when a key is
// dispatched, so it is guarded. The state is in textbox_state.cpp.

/// The `NativeTextBoxInfo` the engine built for the box it is focusing, in the
/// order its constructor takes its arguments: `(FFFFFZIIIIIIZZZ)`.
///
/// The engine does not draw a focused TextBox's contents on Android: a
/// transparent `EditText` over the GL surface paints them, and Cordial's editor
/// needs this spec to do the same.
///
/// The APK strips parameter names, so the slot names come from mocktail's
/// `<init>` hook (`src/jnivm/jnivm.cc`, Apache-2.0) plus captures on the Login
/// screen. A build that renumbers the constructor would make both wrong
/// together. Slots 3 and 4 as height then font size is INFERRED. `z14` is
/// unnamed, likeliest `editable`. Evidence: docs/analysis/log-text-entry.md.
///
/// `CORDIAL_TEXTBOX_FONT_SLOT` (`font_slot` in
/// `crates/cordial-runtime/src/android/editor_font.rs`) overrides the font slot,
/// default 9.
///
/// When a slot is settled, rename it here and in `RawTextBoxInfo` in
/// `crates/cordial-linker-sys/src/game_activity/text.rs` together. A wrong name
/// is worse than none, because it would be believed.
struct CordialTextBoxInfo {
    float x, y, width, height, font_size;
    // The four `Z` slots are widened to `int` rather than kept as `jboolean`:
    // this struct is mirrored field for field in Rust, and a one-byte member
    // between four-byte ones invites a padding mistake.
    int multiline;
    // Slot order follows mocktail's `NativeTextBoxInfo` constructor. The ordinal
    // meanings do not come from there: `Enum.TextYAlignment` is `Top` = 0,
    // `Center` = 1, `Bottom` = 2, and `Enum.TextXAlignment` is `Left` = 0,
    // `Right` = 1, `Center` = 2, which is not alphabetical order. Sources on
    // `RawTextBoxInfo::x_alignment` in
    // `crates/cordial-linker-sys/src/game_activity/text.rs`.
    int x_alignment, y_alignment;
    int text_color;
    // Slots 9-11, named from the same constructor order as the two alignments.
    int font, text_input_type, return_key_type;
    int manual_focus_release, text_wrapped, z14;
};

extern "C" {
void cordial_textbox_last_built(const CordialTextBoxInfo* info);
void cordial_textbox_focused(long long handle, const char* text, const CordialTextBoxInfo* info);
void cordial_textbox_blurred();
void cordial_textbox_property_changed();
void cordial_textbox_engine_text_changed(const char* utf8);
}
