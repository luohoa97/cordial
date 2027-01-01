//! Its own process, because the loader answer is read once and comes from the
//! environment.

// `set_var` is unsafe, see ADR-036.
#![allow(unsafe_code)]

#[test]
fn vulkan_withheld_on_purpose_is_not_a_missing_library() {
    // SAFETY: this binary has one test, so nothing else reads the environment.
    unsafe { std::env::set_var("CORDIAL_NO_VULKAN", "1") };
    let table = cordial_runtime::symtab::build(false, &Default::default());
    assert!(!table.missing_host_libs.contains(&"libvulkan.so.1"), "{:?}", table.missing_host_libs);
    assert!(!table.libraries.contains_key("libvulkan.so.1"));
}
