//! The launcher offers Play in VR only if it hears that the client was built for
//! it, and packaging and CI name only `cordial-runtime/vr`. Losing that wire
//! hides the mode with nothing failing, so this asks the launcher itself.
#![cfg(feature = "vr")]

#[test]
fn the_launcher_offers_vr_when_the_runtime_is_built_for_it() {
    assert!(cordial_shell::vr::COMPILED_IN);
}
