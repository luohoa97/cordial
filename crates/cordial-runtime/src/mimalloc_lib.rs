//! `libmimalloc.so`, a virtual library over the vendored mimalloc, in case the
//! engine asks. It does not need to: mimalloc is statically linked into
//! `libroblox.so`
//! ([ADR-040](../../../../docs/adr/ADR-040-the-engine-already-runs-mimalloc.md)).
//! The real allocator, not stubs: claiming mimalloc while allocating through
//! glibc would be a stub that lies.

use std::ffi::c_void;

use libmimalloc_sys as mi;

/// The soname to `dlopen`. `INFERRED` from the file Sober ships; never observed
/// being asked for.
pub const LIBRARY_NAME: &str = "libmimalloc.so";

/// Symbols exported under `libmimalloc.so`: allocation, lifecycle and option
/// accessors, not mimalloc's full surface. Extend from `libmimalloc-sys`'s
/// `extended` feature if a trace shows a gap.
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
        // Options take the enum value, not a name; the `mi_option_*` log lines
        // are Roblox's own naming.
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
