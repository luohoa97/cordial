//! `libmimalloc.so`, backed by the vendored mimalloc rather than a stub.
//!
//! **The engine does not need it**: mimalloc is statically linked into
//! `libroblox.so` itself
//! ([ADR-040](../../../../docs/adr/ADR-040-the-engine-already-runs-mimalloc.md)),
//! and no `dlopen` or `dlsym` naming it has been observed. This is the answer to
//! "what if the engine asks", registered as a virtual library the way
//! `android::vulkan` is.
//!
//! It links the real allocator (`libmimalloc-sys`) rather than a few functions
//! returning plausible numbers, because an engine told mimalloc is there while it
//! allocates through glibc would be a stub that lies.

use std::ffi::c_void;

use libmimalloc_sys as mi;

/// The soname the engine would need to `dlopen` to find this. Not confirmed —
/// `INFERRED` from Sober shipping a file of exactly this name beside its
/// binary — because the guest was never observed asking for it by any name in
/// a Cordial run; see the module doc comment.
pub const LIBRARY_NAME: &str = "libmimalloc.so";

/// Symbols exported under `libmimalloc.so`.
///
/// This is not mimalloc's full surface (upstream has well over a hundred
/// entry points); it is the allocation primitives, the lifecycle hooks, and
/// the option accessors — `mi_option_get`/`mi_option_set` and friends — that
/// the ~forty `mi_option_*=value` lines in the real log imply the engine
/// queries by, rather than one exported symbol per option name (the
/// `mi_option_show_errors`-shaped strings sitting in `libroblox.so` are option
/// *names* for that log line, not symbols anything dlsyms — mimalloc's own
/// options are a C enum, not one function per option). Extend this list from
/// `libmimalloc-sys`'s `extended` feature if a future trace shows the engine
/// asking for something not covered here.
pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    macro_rules! f {
        ($name:literal, $fn:expr) => {
            ($name, $fn as *const () as *mut c_void)
        };
    }
    vec![
        // Presence probe. Real mimalloc's version encoding, e.g. 217 for 2.1.7.
        f!("mi_version", mi::mi_version),
        // Core allocation, the functions an integration actually allocates
        // through once it has decided mimalloc is present.
        f!("mi_malloc", mi::mi_malloc),
        f!("mi_zalloc", mi::mi_zalloc),
        f!("mi_calloc", mi::mi_calloc),
        f!("mi_realloc", mi::mi_realloc),
        f!("mi_free", mi::mi_free),
        f!("mi_malloc_aligned", mi::mi_malloc_aligned),
        f!("mi_zalloc_aligned", mi::mi_zalloc_aligned),
        f!("mi_realloc_aligned", mi::mi_realloc_aligned),
        f!("mi_usable_size", mi::mi_usable_size),
        f!("mi_strdup", mi::mi_strdup),
        // Lifecycle. Real Android's process/thread teardown calls these;
        // without them a thread that exits leaks its heap's segments back to
        // mimalloc's arena instead of returning them to the OS.
        f!("mi_process_init", mi::mi_process_init),
        f!("mi_thread_init", mi::mi_thread_init),
        f!("mi_thread_done", mi::mi_thread_done),
        f!("mi_collect", mi::mi_collect),
        // Options. `mi_option_get`/`mi_option_set` take the enum value as an
        // int, not a name — the ~forty `mi_option_*` lines in the real log are
        // this loop's own after-the-fact naming of each enum entry for the
        // reader, produced by Roblox's code, not by a symbol lookup per name.
        f!("mi_option_get", mi::mi_option_get),
        f!("mi_option_set", mi::mi_option_set),
        f!("mi_option_is_enabled", mi::mi_option_is_enabled),
        f!("mi_option_set_enabled", mi::mi_option_set_enabled),
        f!("mi_option_set_enabled_default", mi::mi_option_set_enabled_default),
        // Diagnostics. `mi_option_show_stats`/`mi_option_verbose` control
        // whether the engine ever calls these; wiring them up costs nothing.
        f!("mi_stats_reset", mi::mi_stats_reset),
        f!("mi_stats_print_out", mi::mi_stats_print_out),
    ]
}
