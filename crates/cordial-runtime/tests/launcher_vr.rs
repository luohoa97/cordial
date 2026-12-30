//! The launcher offers Play in VR only if it hears that the client was built for
//! it, and packaging and CI name only `cordial-runtime/vr`. Losing that wire
//! hides the mode with nothing failing, so this asks the launcher itself.
#![cfg(feature = "vr")]

#[test]
// The constant is the thing under test: it is true only if the feature reached the launcher.
#[allow(clippy::assertions_on_constants)]
fn the_launcher_offers_vr_when_the_runtime_is_built_for_it() {
    assert!(launcher::vr::COMPILED_IN);
}
