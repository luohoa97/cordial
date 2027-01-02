//! Builds the `{soname -> {symbol -> address}}` tables handed to the linker: each
//! import resolves from the **host** (libm, libz, GLES/EGL) or a **stub**.
//!
//! `libc` is deliberately *not* resolved from the host by default: the libcs
//! disagree on `struct stat`, `pthread_mutex_t`, `DIR`, `FILE` and `sigset_t`
//! (docs/base-evaluation.md §4). Individual symbols laid out identically can be,
//! after comparing the ABI per symbol (see `bionic::pthread`'s `once`).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{c_char, c_int, c_void, CString};

use crate::elf::Binding;
use crate::stubs::SYMBOLS;

/// Symbol prefix -> the Android library that provides it. These have no host
/// equivalent, so they are always stubbed; the mapping only decides which
/// soname Cordial registers them under.
const ANDROID_PREFIXES: &[(&str, &str)] = &[
    ("AMedia", "libmediandk.so"),
    ("AMEDIA", "libmediandk.so"),
    ("AImage", "libmediandk.so"),
    ("AIMAGE", "libmediandk.so"),
    ("AndroidBitmap", "libjnigraphics.so"),
    ("__android_log", "liblog.so"),
    ("android_set_abort_message", "liblog.so"),
    ("android_get_device_api_level", "liblog.so"),
    ("ANative", "libandroid.so"),
    ("AAsset", "libandroid.so"),
    ("AInput", "libandroid.so"),
    ("AKey", "libandroid.so"),
    ("AMotion", "libandroid.so"),
    ("ALooper", "libandroid.so"),
    ("ASensor", "libandroid.so"),
    ("AChoreographer", "libandroid.so"),
    ("AConfiguration", "libandroid.so"),
    ("ATrace", "libandroid.so"),
    ("AHardwareBuffer", "libandroid.so"),
    ("ASharedMemory", "libandroid.so"),
    ("APerformanceHint", "libandroid.so"),
    ("AObb", "libandroid.so"),
    ("AStorageManager", "libandroid.so"),
    ("ASurface", "libandroid.so"),
    ("AFont", "libandroid.so"),
    ("ASystemFont", "libandroid.so"),
    // OpenSL ES. Current Roblox builds reference these directly rather than
    // through `dlsym`, and seven of the eight are data symbols, so they must
    // resolve at load time or `libroblox.so` does not load at all.
    ("SL_IID_", "libOpenSLES.so"),
    ("slCreateEngine", "libOpenSLES.so"),
];

/// The soname FMOD `dlopen`s once `FMOD.supportsAAudio()` says yes.
pub const AAUDIO_LIBRARY_NAME: &str = "libaaudio.so";

/// libdl's surface, which the bionic linker answers itself.
///
/// **Never resolve these from the host**: glibc exports them all, and the engine's
/// `dlopen` would then ask glibc for libraries only the bionic linker knows.
/// `build.rs` skips the same names; change both.
const LINKER_PROVIDED: &[&str] = &["dlopen", "dlsym", "dlclose", "dlerror", "dladdr", "dl_iterate_phdr", "dlvsym"];

/// In `libroblox.so`'s `DT_NEEDED` but contributing no undefined symbols — they
/// are consulted via `dlsym` at runtime, if at all. They still have to exist for
/// the `DT_NEEDED` walk to succeed.
pub const EMPTY_LIBRARIES: &[&str] = &["libOpenMAXAL.so"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Implemented by Cordial itself (see `bionic`).
    Cordial,
    /// The host's own library, used directly.
    Host,
    /// Not implemented yet.
    Stub,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Cordial => "cordial",
            Source::Host => "host",
            Source::Stub => "stub",
        }
    }
}

pub struct Entry {
    pub symbol: &'static str,
    pub address: *mut c_void,
    pub source: Source,
}

#[derive(Default, Clone, Copy)]
pub struct Stats {
    pub cordial: usize,
    pub host: usize,
    pub stub: usize,
}

impl Stats {
    fn record(&mut self, source: Source) {
        match source {
            Source::Cordial => self.cordial += 1,
            Source::Host => self.host += 1,
            Source::Stub => self.stub += 1,
        }
    }
}

/// An import the engine has and nothing here can answer.
pub struct Unprovidable {
    pub symbol: String,
    /// Weak imports are resolved to zero by the linker and do not stop a load.
    pub binding: Binding,
    /// What sort of thing it looked like, for the reader of the log.
    pub why: String,
}

pub struct SymbolTable {
    pub libraries: BTreeMap<&'static str, Vec<Entry>>,
    pub stats: BTreeMap<&'static str, Stats>,
    /// Host libraries that could not be opened; their symbols fell back to stubs.
    pub missing_host_libs: Vec<&'static str>,
    /// Imports the stub table has never heard of that the host answered.
    pub beyond_stub_table: Vec<(String, &'static str)>,
    /// Imports nothing can answer. A strong one here means the load is about
    /// to fail, and this is the only place that says which symbol and why.
    pub unprovidable: Vec<Unprovidable>,
}

impl SymbolTable {
    pub fn totals(&self) -> Stats {
        self.stats.values().fold(Stats::default(), |mut acc, s| {
            acc.cordial += s.cordial;
            acc.host += s.host;
            acc.stub += s.stub;
            acc
        })
    }
}

/// How a symbol is classified before resolution is attempted.
enum Class {
    /// Android-only; no host implementation exists.
    Android(&'static str),
    /// Khronos API; try the host, fall back to a stub, but always register under
    /// the given soname so the bucketing stays honest either way.
    Khronos(&'static str),
    /// Anything else — libc, libm, libz. Whichever host library answers decides.
    Generic,
}

fn classify(symbol: &str) -> Class {
    // `gl`/`egl` followed by a capital, so `glob` and friends do not match.
    if let Some(rest) = symbol.strip_prefix("egl")
        && rest.starts_with(char::is_uppercase)
    {
        return Class::Khronos("libEGL.so");
    }
    if let Some(rest) = symbol.strip_prefix("gl")
        && rest.starts_with(char::is_uppercase)
    {
        return Class::Khronos("libGLESv2.so");
    }
    for (prefix, lib) in ANDROID_PREFIXES {
        if symbol.starts_with(prefix) {
            return Class::Android(lib);
        }
    }
    Class::Generic
}

/// The soname a symbol is registered under when nothing more specific applies.
fn fallback_library(class: &Class) -> &'static str {
    match class {
        Class::Android(lib) | Class::Khronos(lib) => lib,
        Class::Generic => "libc.so",
    }
}

/// The Android soname an import belongs under when nothing has claimed it:
/// the prefix table above, and `libc.so` for everything else. Public for the
/// arm64 guest's table (`guest::link`), which buckets names the same way.
pub fn library_for(symbol: &str) -> &'static str {
    fallback_library(&classify(symbol))
}

/// Where a symbol resolves from before any stub. `None` means nothing here can
/// answer it.
fn resolve(
    symbol: &str,
    class: &Class,
    overrides: &BTreeMap<&'static str, *mut c_void>,
    host_libs: &[HostLib],
    libc: Option<&HostLib>,
) -> Option<(&'static str, *mut c_void, Source)> {
    // Cordial's own implementations win over everything. They exist because
    // neither the host nor a stub is correct for these; see `bionic`.
    if let Some(&addr) = overrides.get(symbol) {
        return Some((fallback_library(class), addr, Source::Cordial));
    }
    match class {
        // No host has these, so there is nothing to try.
        Class::Android(_) => None,
        // Always register under the Khronos soname even when the host answers,
        // so the bucketing stays honest either way.
        Class::Khronos(lib) => lookup(host_libs, symbol).map(|(_, addr)| (*lib, addr, Source::Host)),
        Class::Generic => match lookup(host_libs, symbol) {
            Some((provides, addr)) => Some((provides, addr, Source::Host)),
            None => libc.and_then(|l| l.lookup(symbol)).map(|addr| ("libc.so", addr, Source::Host)),
        },
    }
}

/// Build the full table.
///
/// `host_libc` resolves libc from the host too, which is ABI-unsafe and only for
/// seeing how far execution gets. `imports` is the engine ELF's own list, so a
/// new import the host has needs no edit to `undefined-symbols.tsv` (#15). One
/// the host cannot answer goes in `unprovidable`, never a stub.
pub fn build(host_libc: bool, imports: &crate::elf::Imports) -> SymbolTable {
    // (host soname, Android soname it stands in for)
    //
    // libstdc++ and libgcc_s are for `__gxx_personality_v0`: stubbed, a C++
    // throw during static initialisation aborts the load.
    let candidates: &[(&'static str, &'static str)] = &[
        ("libm.so.6", "libm.so"),
        ("libz.so.1", "libz.so"),
        ("libGLESv2.so.2", "libGLESv2.so"),
        ("libEGL.so.1", "libEGL.so"),
        ("libstdc++.so.6", "libc.so"),
        ("libgcc_s.so.1", "libc.so"),
    ];

    let overrides: BTreeMap<&'static str, *mut c_void> = crate::bionic::function_overrides()
        .into_iter()
        .chain(crate::bionic::data_overrides())
        .chain(crate::android::overrides())
        .collect();

    let mut host_libs = Vec::new();
    let mut missing_host_libs = Vec::new();
    for (soname, provides) in candidates {
        match HostLib::open(soname, provides) {
            Some(lib) => host_libs.push(lib),
            None => missing_host_libs.push(*soname),
        }
    }
    let libc = host_libc.then(|| HostLib::open("libc.so.6", "libc.so")).flatten();

    let mut table = SymbolTable {
        libraries: BTreeMap::new(),
        stats: BTreeMap::new(),
        missing_host_libs,
        beyond_stub_table: Vec::new(),
        unprovidable: Vec::new(),
    };

    for (symbol, stub) in SYMBOLS.iter() {
        let class = classify(symbol);
        let (library, address, source) = resolve(symbol, &class, &overrides, &host_libs, libc.as_ref()).unwrap_or((
            fallback_library(&class),
            *stub as *mut c_void,
            Source::Stub,
        ));

        table.libraries.entry(library).or_default().push(Entry { symbol, address, source });
        table.stats.entry(library).or_default().record(source);
    }

    // Everything the engine imports that the stub table has never heard of (#15).
    let known: BTreeSet<&str> = SYMBOLS.iter().map(|(s, _)| *s).collect();
    for (symbol, binding) in imports {
        let name = symbol.as_str();
        if known.contains(name) || LINKER_PROVIDED.contains(&name) {
            continue;
        }
        let class = classify(name);
        match resolve(name, &class, &overrides, &host_libs, libc.as_ref()) {
            Some((library, address, source)) => {
                // Leaked on purpose: the table lives as long as the process.
                let leaked: &'static str = Box::leak(symbol.clone().into_boxed_str());
                table.libraries.entry(library).or_default().push(Entry { symbol: leaked, address, source });
                table.stats.entry(library).or_default().record(source);
                table.beyond_stub_table.push((symbol.clone(), library));
            }
            None => table.unprovidable.push(Unprovidable {
                symbol: symbol.clone(),
                binding: *binding,
                why: match class {
                    Class::Android(lib) => {
                        format!("an Android API belonging to {lib}, which needs implementing here")
                    }
                    Class::Khronos(_) => "no GLES or EGL on this host defines it".to_string(),
                    Class::Generic => "no host library defines it".to_string(),
                },
            }),
        }
    }

    for name in EMPTY_LIBRARIES {
        table.libraries.entry(name).or_default();
        table.stats.entry(name).or_default();
    }

    // Vulkan is `dlopen`ed, so it is registered as its own virtual library
    // exporting `vkGetInstanceProcAddr` (`android::vulkan`). With no host Vulkan
    // it is left unregistered, and the engine falls through to GLES.
    match crate::android::vulkan::get_instance_proc_addr_symbol() {
        Some(addr) => {
            for name in crate::android::vulkan::LIBRARY_NAMES {
                table.libraries.entry(name).or_default().push(Entry {
                    symbol: "vkGetInstanceProcAddr",
                    address: addr,
                    source: Source::Cordial,
                });
                table.stats.entry(name).or_default().record(Source::Cordial);
            }
        }
        // Withheld on purpose is not missing, and `link` warns about what is.
        None if crate::android::vulkan::withheld() => {}
        None => table.missing_host_libs.push("libvulkan.so.1"),
    }

    // mimalloc, the same shape: a virtual library for whatever `dlopen`s it
    // (see `mimalloc_lib`).
    {
        let mimalloc = table.libraries.entry(crate::mimalloc_lib::LIBRARY_NAME).or_default();
        for (symbol, address) in crate::mimalloc_lib::overrides() {
            mimalloc.push(Entry { symbol, address, source: Source::Cordial });
            table.stats.entry(crate::mimalloc_lib::LIBRARY_NAME).or_default().record(Source::Cordial);
        }
    }

    // AAudio, likewise `dlopen`ed. Registered unless `CORDIAL_AUDIO=java`; FMOD
    // still asks `supportsAAudio()` before using it. The condition comes from
    // `bionic::aaudio_selected` so the two cannot disagree.
    if crate::bionic::aaudio_selected() {
        let aaudio = table.libraries.entry(AAUDIO_LIBRARY_NAME).or_default();
        for (symbol, address) in crate::bionic::aaudio_overrides() {
            aaudio.push(Entry { symbol, address, source: Source::Cordial });
            table.stats.entry(AAUDIO_LIBRARY_NAME).or_default().record(Source::Cordial);
        }
    }

    table
}

fn lookup(libs: &[HostLib], symbol: &str) -> Option<(&'static str, *mut c_void)> {
    libs.iter().find_map(|lib| lib.lookup(symbol).map(|addr| (lib.provides, addr)))
}

/// A host shared object consulted for real implementations.
struct HostLib {
    provides: &'static str,
    /// Filename prefix a symbol's defining object must have to count as ours,
    /// e.g. `libm.so` for `libm.so.6`.
    soname_stem: &'static str,
    /// Whether vDSO-provided symbols count as this library's.
    accepts_vdso: bool,
    handle: *mut c_void,
}

impl HostLib {
    fn open(soname: &'static str, provides: &'static str) -> Option<Self> {
        let name = CString::new(soname).ok()?;
        // SAFETY: `name` outlives the call and is NUL-terminated.
        let handle = unsafe { host_dlopen(name.as_ptr(), RTLD_NOW | RTLD_GLOBAL) };
        let soname_stem = soname.split_once(".so").map_or(soname, |(stem, _)| {
            // "libm.so.6" -> "libm.so"
            &soname[..stem.len() + 3]
        });
        (!handle.is_null()).then_some(HostLib {
            provides,
            soname_stem,
            accepts_vdso: soname.starts_with("libc."),
            handle,
        })
    }

    fn lookup(&self, symbol: &str) -> Option<*mut c_void> {
        let name = CString::new(symbol).ok()?;
        // SAFETY: `handle` came from dlopen and is never closed; `name` is valid.
        let addr = unsafe { host_dlsym(self.handle, name.as_ptr()) };
        if addr.is_null() {
            return None;
        }
        // `dlsym` searches dependencies, so asking libm for `memcpy` succeeds.
        // Check the *defining* object, or libc would resolve from the host
        // unasked.
        (self.defines(addr)).then_some(addr)
    }

    fn defines(&self, addr: *mut c_void) -> bool {
        let mut info = DlInfo::default();
        // SAFETY: `addr` came from dlsym and `info` is a valid out-parameter.
        if unsafe { host_dladdr(addr, &mut info) } == 0 || info.dli_fname.is_null() {
            return false;
        }
        // SAFETY: dladdr filled dli_fname with a NUL-terminated path.
        let path = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) };
        let path = path.to_string_lossy();
        let file = path.rsplit('/').next().unwrap_or(&path);

        if file.starts_with(self.soname_stem) {
            return true;
        }
        // glibc puts gettimeofday, time and clock_gettime in the vDSO, so dladdr
        // attributes them to linux-vdso.so.1 rather than libc. They are still the
        // implementation libc would have given us.
        self.accepts_vdso && file.starts_with("linux-vdso")
    }
}

/// `Dl_info`, laid out to match glibc's.
#[repr(C)]
struct DlInfo {
    dli_fname: *const c_char,
    dli_fbase: *mut c_void,
    dli_sname: *const c_char,
    dli_saddr: *mut c_void,
}

impl Default for DlInfo {
    fn default() -> Self {
        DlInfo {
            dli_fname: std::ptr::null(),
            dli_fbase: std::ptr::null_mut(),
            dli_sname: std::ptr::null(),
            dli_saddr: std::ptr::null_mut(),
        }
    }
}

// The *host* dynamic loader, not the bionic one. Declared directly rather than
// taking a dependency on the `libc` crate for two functions.
unsafe extern "C" {
    #[link_name = "dlopen"]
    fn host_dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    #[link_name = "dlsym"]
    fn host_dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    #[link_name = "dladdr"]
    fn host_dladdr(addr: *mut c_void, info: *mut DlInfo) -> c_int;
}

const RTLD_NOW: c_int = 2;
const RTLD_GLOBAL: c_int = 0x100;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_khronos_by_shape_not_prefix() {
        assert!(matches!(classify("glDrawArrays"), Class::Khronos("libGLESv2.so")));
        assert!(matches!(classify("eglGetDisplay"), Class::Khronos("libEGL.so")));
        // `glob` and `globfree` are libc, not GLES.
        assert!(matches!(classify("glob"), Class::Generic));
        assert!(matches!(classify("globfree"), Class::Generic));
    }

    #[test]
    fn classifies_android_apis() {
        assert!(matches!(classify("ANativeWindow_lock"), Class::Android("libandroid.so")));
        assert!(matches!(classify("__android_log_print"), Class::Android("liblog.so")));
        assert!(matches!(classify("AMediaCodec_start"), Class::Android("libmediandk.so")));
    }

    #[test]
    fn plain_libc_is_generic() {
        assert!(matches!(classify("memcpy"), Class::Generic));
        assert!(matches!(classify("pthread_create"), Class::Generic));
    }

    /// A symbol the host provides that `undefined-symbols.tsv` has never
    /// mentioned still resolves (#15). The assertion below checks it is absent.
    #[test]
    fn a_host_symbol_absent_from_the_stub_table_still_resolves() {
        assert!(
            !SYMBOLS.iter().any(|(s, _)| *s == "hypotl"),
            "hypotl has been added to the stub table; this test needs a symbol that has not"
        );

        let mut imports = crate::elf::Imports::new();
        imports.insert("hypotl".to_string(), Binding::Strong);
        let table = build(false, &imports);

        assert!(
            table.unprovidable.is_empty(),
            "libm has hypotl: {:?}",
            table.unprovidable.iter().map(|u| &u.symbol).collect::<Vec<_>>()
        );
        let entry = table
            .libraries
            .get("libm.so")
            .expect("libm.so registered")
            .iter()
            .find(|e| e.symbol == "hypotl")
            .expect("hypotl resolved into libm.so");
        assert_eq!(entry.source, Source::Host);
        assert_eq!(table.beyond_stub_table, vec![("hypotl".to_string(), "libm.so")]);
    }

    /// The other half of the same issue, and the half that must stay loud: a
    /// symbol nothing can answer is reported, not quietly given a zero.
    #[test]
    fn a_symbol_nothing_provides_is_reported_rather_than_stubbed() {
        let name = "cordial_no_such_symbol_anywhere";
        let mut imports = crate::elf::Imports::new();
        imports.insert(name.to_string(), Binding::Strong);
        let table = build(false, &imports);

        assert!(table.beyond_stub_table.is_empty());
        let reported = table.unprovidable.iter().find(|u| u.symbol == name).expect("reported as unprovidable");
        assert_eq!(reported.binding, Binding::Strong);
        assert!(
            !table.libraries.values().flatten().any(|e| e.symbol == name),
            "it must not be registered at all -- an unregistered symbol is what makes \
             the linker fail by name, which is the whole point"
        );
    }

    /// glibc exports `dlopen`, so the host lookup for it *succeeds*. Taking it
    /// would hand the guest our loader, and its `dlopen("libvulkan.so")` would
    /// then ask glibc for a library only the bionic linker knows about.
    #[test]
    fn libdl_is_never_taken_from_the_host() {
        let mut imports = crate::elf::Imports::new();
        for name in LINKER_PROVIDED {
            imports.insert(name.to_string(), Binding::Strong);
        }
        let table = build(true, &imports);

        assert!(table.beyond_stub_table.is_empty(), "{:?}", table.beyond_stub_table);
        assert!(table.unprovidable.is_empty(), "nor reported as a gap: the linker has them");
        for name in LINKER_PROVIDED {
            assert!(
                !table.libraries.values().flatten().any(|e| e.symbol == *name),
                "{name} was registered from the host"
            );
        }
    }

    /// A weak import nothing provides is still reported, but marked -- the
    /// eight in `libroblox.so` go unresolved on every healthy launch, and a
    /// message saying the load is about to fail would be wrong every time.
    #[test]
    fn a_weak_gap_is_recorded_as_weak() {
        let mut imports = crate::elf::Imports::new();
        imports.insert("cordial_no_such_weak_hook".to_string(), Binding::Weak);
        let table = build(false, &imports);
        assert_eq!(table.unprovidable.len(), 1);
        assert_eq!(table.unprovidable[0].binding, Binding::Weak);
    }

    /// These must resolve without `--host-libc`: as stubs they returned success
    /// the caller could not survive.
    #[test]
    fn thread_local_storage_resolves_without_host_libc() {
        let table = build(false, &Default::default());
        let libc = table.libraries.get("libc.so").expect("libc.so registered");
        for symbol in
            ["pthread_once", "pthread_key_create", "pthread_key_delete", "pthread_getspecific", "pthread_setspecific"]
        {
            let entry = libc
                .iter()
                .find(|e| e.symbol == symbol)
                .unwrap_or_else(|| panic!("{symbol} is not in the table at all"));
            assert_eq!(
                entry.source,
                Source::Cordial,
                "{symbol} fell back to a {} — a stub for it returns a lie",
                entry.source.label()
            );
        }
    }
}
