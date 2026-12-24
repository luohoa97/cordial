//! Bindings to the AOSP bionic linker, retargeted to the host by
//! `mcpelauncher-linker` and wrapped in `native/shim.cpp`.
//!
//! This crate is deliberately thin: it exposes the linker's operations and
//! nothing else. Symbol-table policy — what Cordial provides for each Android
//! library — lives in `cordial-runtime`.

// The other ABI-edge crate: everything here is a `extern "C"` call across
// into `native/shim.cpp`, or a raw pointer handed back from it. See
// [ADR-036](../../../docs/adr/ADR-036-unsafe-is-a-boundary-not-a-convention.md).
#![allow(unsafe_code)]

// Every public function in `game_activity` and `jni` that takes a resolved
// native function pointer (`native`/`f`: `*mut c_void`) is `unsafe fn` with a
// `# Safety` doc, rather than wrapping the pointer in a handle newtype. Both
// were considered (see ADR-036's "A pre-existing clippy failure" section and
// the issue it links): the newtype was rejected because the pointer is not
// held here at all -- every call site in `cordial-runtime` resolves it once
// via `Library::symbol` and stores it as a raw `usize` in its own long-lived
// state (a bootstrap plan, a `OnceLock`, an `AtomicPtr`), re-casting it back
// to `*mut c_void` at each call. A newtype would have to live in that storage
// to buy anything, which means rewriting the zero-checks and struct fields
// those 84 call sites already use rather than just marking the call unsafe --
// a behaviour-risking change for a lint fix that is not supposed to change
// behaviour at all. Marking the function `unsafe` and documenting the
// contract puts the obligation where the pointer's real origin already is:
// the caller that resolved it.

use std::ffi::{c_char, c_int, c_void, CStr, CString};

mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    extern "C" {
        pub fn cordial_linker_init();
        pub fn cordial_linker_load_library(
            name: *const c_char,
            names: *const *const c_char,
            addrs: *const *mut c_void,
            n: usize,
        ) -> *mut c_void;
        pub fn cordial_linker_update_ld_library_path(path: *const c_char);
        pub fn cordial_linker_dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        // `CORDIAL_TIME_CTORS` only; see patches/README.md. Not called from the
        // default load path.
        pub fn cordial_linker_defer_next_ctors(defer: c_int);
        pub fn cordial_linker_run_deferred_ctors(handle: *mut c_void);
        pub fn cordial_linker_defer_available() -> c_int;
        // docs/vr/dynarmic-design.md §2 and patches/0006.
        pub fn cordial_linker_set_guest_machine(machine: c_int) -> c_int;
        pub fn cordial_linker_mark_guest(handle: *mut c_void, machine: c_int) -> c_int;
        pub fn cordial_linker_guest_ctors(
            handle: *mut c_void,
            machine: *mut c_int,
            init_func: *mut *mut c_void,
            init_array: *mut *mut *mut c_void,
        ) -> usize;
        pub fn cordial_linker_dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        pub fn cordial_linker_dlerror() -> *const c_char;
        pub fn cordial_linker_get_library_base(handle: *mut c_void) -> usize;
        pub fn cordial_linker_get_library_code_region(handle: *mut c_void, base: *mut usize, size: *mut usize);
    }
}

/// `RTLD_NOW` — resolve every relocation at load time. Cordial always uses this:
/// a lazy load would report success and then fail later on an unrelated call.
pub const RTLD_NOW: c_int = 2;
pub const RTLD_LAZY: c_int = 1;

/// A library loaded by, or registered with, the bionic linker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Library(*mut c_void);

// The linker keeps its own global state under its own lock; a handle is just an
// index into it. Sending one between threads is no less safe than using it.
unsafe impl Send for Library {}

impl Library {
    pub fn as_ptr(self) -> *mut c_void {
        self.0
    }

    /// Base address the object was mapped at.
    pub fn base(self) -> usize {
        unsafe { ffi::cordial_linker_get_library_base(self.0) }
    }

    /// Address and length of the executable segment.
    pub fn code_region(self) -> (usize, usize) {
        let (mut base, mut size) = (0usize, 0usize);
        unsafe { ffi::cordial_linker_get_library_code_region(self.0, &mut base, &mut size) };
        (base, size)
    }

    pub fn symbol(self, name: &str) -> Option<*mut c_void> {
        let c = CString::new(name).ok()?;
        let p = unsafe { ffi::cordial_linker_dlsym(self.0, c.as_ptr()) };
        if p.is_null() {
            return None;
        }
        match SYMBOL_FILTER.get() {
            Some(f) => f(self, name, p),
            None => Some(p),
        }
    }
}

/// What a host caller gets for a symbol of a library whose code the CPU
/// cannot run: given the library, the name and the address the linker found,
/// a host-callable address or nothing.
pub type SymbolFilter = Box<dyn Fn(Library, &str, *mut c_void) -> Option<*mut c_void> + Send + Sync>;

static SYMBOL_FILTER: std::sync::OnceLock<SymbolFilter> = std::sync::OnceLock::new();

/// Installs the process's [`SymbolFilter`], once. Under the arm64 guest
/// (docs/vr/dynarmic-design.md §3.3) every caller of [`Library::symbol`] --
/// `cordial-run`'s bring-up and the bridges that call engine natives -- calls
/// the address it gets back as a host function, and a guest address called
/// that way runs arm64 bytes as x86. The filter turns it into a host entry
/// that runs the guest function, or refuses it.
pub fn set_symbol_filter(f: SymbolFilter) -> bool {
    SYMBOL_FILTER.set(f).is_ok()
}

/// Initialise the linker's solist and register its built-in `libdl.so`.
///
/// Must be called once, before anything else in this module.
pub fn init() {
    unsafe { ffi::cordial_linker_init() }
}

/// Register a virtual library: an soname that exists only as the symbol table
/// given here. This is how Cordial provides `libc.so`, `libandroid.so`,
/// `libEGL.so` and the rest — the loaded object's `DT_NEEDED` entries resolve
/// against these instead of against anything on disk.
pub fn register(name: &str, symbols: &[(String, *mut c_void)]) -> Result<Library, Error> {
    // bionic's soinfo::set_soname() stores the pointer it is given rather than
    // copying the string (linker_soinfo.cpp: `soname_ = soname`). AOSP gets away
    // with it because callers pass string literals. A CString dropped at the end
    // of this function would leave every registered library with a dangling
    // soname, and DT_NEEDED lookups would then silently fail to match.
    //
    // So the name is leaked deliberately. There are a dozen of these for the
    // process lifetime.
    let cname: &'static CString = Box::leak(Box::new(CString::new(name)?));

    let cnames = symbols.iter().map(|(s, _)| CString::new(s.as_str())).collect::<Result<Vec<_>, _>>()?;
    let name_ptrs: Vec<*const c_char> = cnames.iter().map(|c| c.as_ptr()).collect();
    let addrs: Vec<*mut c_void> = symbols.iter().map(|(_, a)| *a).collect();

    let handle =
        unsafe { ffi::cordial_linker_load_library(cname.as_ptr(), name_ptrs.as_ptr(), addrs.as_ptr(), symbols.len()) };
    if handle.is_null() {
        Err(Error::Linker(last_error()))
    } else {
        Ok(Library(handle))
    }
}

/// Directory the linker searches for real objects.
pub fn set_library_path(path: &str) -> Result<(), Error> {
    let c = CString::new(path)?;
    unsafe { ffi::cordial_linker_update_ld_library_path(c.as_ptr()) };
    Ok(())
}

/// `EM_AARCH64`: the one guest machine the loader knows how to relocate.
pub const EM_AARCH64: c_int = 183;

/// Accept ELF objects for `machine` besides the host's own, to be run by a
/// translator rather than the CPU (docs/vr/dynarmic-design.md §2). From here
/// on every object binds only to definitions of its own instruction set, and
/// a guest object's constructors are never called by the host.
///
/// Fails when the loader was built without `patches/0006`.
pub fn set_guest_machine(machine: c_int) -> Result<(), Error> {
    // SAFETY: sets one integer in the linker.
    if unsafe { ffi::cordial_linker_set_guest_machine(machine) } == 1 {
        Ok(())
    } else {
        Err(Error::Linker("guest linking needs patches/0006, which this loader was built without".into()))
    }
}

/// [`register`], for a library whose addresses are guest code (stubs in the
/// translator's stub page, or guest-visible data). Only guest objects bind to
/// it, and a guest object binds to nothing else.
pub fn register_guest(name: &str, machine: c_int, symbols: &[(String, *mut c_void)]) -> Result<Library, Error> {
    let lib = register(name, symbols)?;
    // SAFETY: `lib` is a handle the linker just returned.
    if unsafe { ffi::cordial_linker_mark_guest(lib.0, machine) } == 1 {
        Ok(lib)
    } else {
        Err(Error::Linker("guest linking needs patches/0006, which this loader was built without".into()))
    }
}

/// A guest object's constructors, which the loader left for the translator:
/// its machine (0 for a host object), `DT_INIT` (null if absent) and
/// `DT_INIT_ARRAY`. `None` when the loader lacks `patches/0006`.
pub struct GuestCtors {
    pub machine: c_int,
    pub init_func: *mut c_void,
    pub init_array: *mut *mut c_void,
    pub init_array_count: usize,
}

pub fn guest_ctors(lib: Library) -> Option<GuestCtors> {
    let mut c = GuestCtors {
        machine: 0,
        init_func: std::ptr::null_mut(),
        init_array: std::ptr::null_mut(),
        init_array_count: 0,
    };
    // SAFETY: `lib` is a linker handle; the out-parameters are ours.
    let n = unsafe { ffi::cordial_linker_guest_ctors(lib.0, &mut c.machine, &mut c.init_func, &mut c.init_array) };
    if n == usize::MAX {
        return None;
    }
    c.init_array_count = n;
    Some(c)
}

/// Load a real ELF object, resolving its imports against previously registered
/// libraries.
pub fn dlopen(soname: &str, flags: c_int) -> Result<Library, Error> {
    let c = CString::new(soname)?;
    let handle = unsafe { ffi::cordial_linker_dlopen(c.as_ptr(), flags) };
    if handle.is_null() {
        Err(Error::Linker(last_error()))
    } else {
        Ok(Library(handle))
    }
}

/// EXPERIMENTAL, cordial-agent-defer: make the *next* [`dlopen`] call map and
/// relocate the object without running its ELF constructors. The caller must
/// follow up with [`run_deferred_ctors`] on the returned [`Library`] once it
/// wants them to run — nothing else runs them.
///
/// This exists to test whether `libroblox.so`'s constructors (which is where
/// `RbxStorage::init` lives — see `docs/analysis/flag-init.md` §26) can be
/// deferred past Cordial's own directory setup, which currently happens only
/// after `dlopen` returns. It is not wired into the default load path in
/// `cordial-run`; nothing calls this outside an explicit experiment.
/// Whether this loader was built with `patches/0003`, without which
/// [`defer_next_ctors`] does nothing.
pub fn defer_available() -> bool {
    // SAFETY: reads whether a weak symbol resolved.
    unsafe { ffi::cordial_linker_defer_available() != 0 }
}

pub fn defer_next_ctors(defer: bool) {
    unsafe { ffi::cordial_linker_defer_next_ctors(defer as c_int) }
}

/// EXPERIMENTAL, cordial-agent-defer: run whatever construction
/// [`defer_next_ctors`] left pending for `lib`. Idempotent — the underlying
/// `soinfo::call_constructors()` is itself guarded, so calling this on a
/// library that was never deferred (or already constructed) is harmless.
pub fn run_deferred_ctors(lib: Library) {
    unsafe { ffi::cordial_linker_run_deferred_ctors(lib.0) }
}

fn last_error() -> String {
    let p = unsafe { ffi::cordial_linker_dlerror() };
    if p.is_null() {
        "unknown linker error".into()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

#[derive(Debug)]
pub enum Error {
    Linker(String),
    NulByte(std::ffi::NulError),
}

impl From<std::ffi::NulError> for Error {
    fn from(e: std::ffi::NulError) -> Self {
        Error::NulByte(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Linker(s) => write!(f, "{s}"),
            Error::NulByte(e) => write!(f, "invalid name: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// The JNI virtual machine Roblox's native code calls back into.
///
/// Roblox registers 518 natives statically, but the traffic that matters runs the
/// other way: native code reaching for Java classes it expects Android to
/// provide. libjnivm answers those calls and records what was asked for, which is
/// how the framework-API backlog stops being a guess.
pub mod jni;

/// Drive AGDK `GameActivity` bring-up.
///
/// On Android the platform calls `initializeNativeCode` from Java with a real
/// Activity. Cordial builds the arguments through libjnivm and calls the
/// exported JNI native directly. The returned handle is what every later
/// callback carries — surface creation, resize, input.
pub mod game_activity;

/// The accessibility mirror `native/accessibility.cpp` builds from whatever
/// `AccessibilityNodeInfo`/`AccessibilityManager`/`AccessibilityEvent` calls
/// Roblox's engine makes over JNI. Kept as its own top-level module rather
/// than folded into [`game_activity`]: unlike everything else there, nothing
/// here is on the render/input critical path, and
/// `crates/cordial-runtime/src/android/accessibility.rs` is the only caller,
/// so a clean boundary keeps that file's own header comment about what is and
/// is not verified from getting lost among touch/key/IME plumbing.
pub mod accessibility;

/// `native/cordial_log.h`'s two functions, for this crate's own test binary.
/// The real ones are in `cordial-runtime`'s `log_ffi.rs`, which this crate
/// does not link, and the textbox tests reach `android_classes.cpp`, which
/// logs through them. Tracing is off here, so nothing reaches `cordial_log`.
#[cfg(test)]
mod log_stubs;

/// `SharedPreferences` in `native/android_classes.cpp`.
#[cfg(test)]
mod prefs_tests;

/// The PulseAudio backend against a stand-in `libpulse`, which shows what it
/// asks a server for without there being one.
#[cfg(test)]
mod pulse_tests;
