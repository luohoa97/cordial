//! Loading the engine: its symbol table, the bionic linker and `JNI_OnLoad`.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use cordial_linker_sys as linker;
use cordial_runtime::{stubs, symtab};

use crate::args::Options;

/// The loaded engine, with its constructors run.
pub(crate) struct Engine {
    pub(crate) lib: linker::Library,
    /// `CORDIAL_TIME_CTORS`, and when the constructors started.
    time_ctors: bool,
    ctors_started: Instant,
}

/// Load the engine and run its constructors.
pub(crate) fn load_engine(opt: &Options) -> Result<Engine, ExitCode> {
    // `--guest-arm64` links the Quest build for the translator and runs its
    // constructors (M2, M3). With `--app-bridge` the bring-up below then
    // carries on with that library exactly as it would with a native one,
    // its `Java_*` exports reaching the guest through host entries (M4).
    #[cfg(all(feature = "vr", target_arch = "x86_64"))]
    let guest_lib = if opt.guest_arm64 { Some(crate::guest::guest_arm64_link(opt)?) } else { None };
    #[cfg(not(all(feature = "vr", target_arch = "x86_64")))]
    let guest_lib: Option<linker::Library> = None;

    let (lib, time_ctors, elapsed) = match guest_lib {
        Some(lib) => (lib, false, Duration::ZERO),
        None => link_native(opt)?,
    };

    let (code_base, code_size) = lib.code_region();
    tracing::info!(
        target: "linker",
        "LOADED in {elapsed:.0?}: base {:#x}, code {code_base:#x} + {code_size} bytes ({:.1} MB)",
        lib.base(),
        code_size as f64 / (1024.0 * 1024.0)
    );
    let ctors_started = Instant::now();
    if time_ctors {
        linker::run_deferred_ctors(lib);
        tracing::info!(target: "linker", "TIMING constructors: {:.3?}", ctors_started.elapsed());
    }

    // **Here, and only here.** A build in the keyed store records which Cordial
    // last got it as far as a successful `dlopen`, because Cordial's own shim
    // is versioned too and an old Roblox build can import a symbol this one
    // does not answer -- which fails right above this line, before any window
    // appears. A version picker that offers a build nothing has ever loaded is
    // offering that crash, so the record has to be written by the thing that
    // did the loading and after it succeeded. Written anywhere earlier it would
    // say the same thing about a build that crashes and one that does not.
    if let Some(entry) = cordial_update::store::entry_at(std::path::Path::new(&opt.lib_dir)) {
        let _ = cordial_update::store::record_loaded_by(&entry, env!("CARGO_PKG_VERSION"));
    }
    Ok(Engine { lib, time_ctors, ctors_started })
}

/// Link the x86-64 engine with the bionic linker. Also says whether its
/// constructors were held back, and how long the load took.
fn link_native(opt: &Options) -> Result<(linker::Library, bool, Duration), ExitCode> {
    let table = build_table(opt);
    report_table(opt, &table);
    run_gl_probes(opt, &table)?;

    if let Err(why) = cordial_runtime::old_cpu::install() {
        tracing::error!(target: "cordial", "{why}");
        return Err(ExitCode::FAILURE);
    }

    register_libraries(opt, &table)?;
    open_library(opt)
}

/// Resolve every symbol the engine imports, on the host or in Cordial.
fn build_table(opt: &Options) -> symtab::SymbolTable {
    // Ask the engine what it imports rather than trusting the checked-in list.
    // `docs/analysis/undefined-symbols.tsv` still generates the stubs, but it is
    // no longer the gate: a Roblox update that adds an ordinary libc import used
    // to stop the client loading until somebody regenerated that file, which
    // happened for `hypotf` and again for `getpwuid_r`. Issue #15.
    let (imports, unreadable) = cordial_runtime::elf::undefined_symbols_in_dir(std::path::Path::new(&opt.lib_dir));
    for (path, why) in &unreadable {
        tracing::warn!(target: "linker", "could not read imports from {path}: {why}");
    }
    tracing::debug!(
        target: "linker",
        "engine imports: {} symbols across {}",
        imports.len(),
        opt.lib_dir
    );

    let mut table = symtab::build(opt.host_libc, &imports);

    // An import another library in the same directory exports is the linker's
    // to resolve against that library, and is not a gap. The Quest build's 73
    // `xr*` and `ovr_*` imports are all of that kind, and counting them buried
    // the three that were real. See `elf::defined_symbols_in_dir`.
    let siblings = cordial_runtime::elf::defined_symbols_in_dir(std::path::Path::new(&opt.lib_dir));
    let before = table.unprovidable.len();
    table.unprovidable.retain(|u| !siblings.contains(&u.symbol));
    let answered_by_siblings = before - table.unprovidable.len();
    if answered_by_siblings > 0 {
        tracing::debug!(
            target: "linker",
            "{answered_by_siblings} more imports are exported by other libraries in {}, \
             which the linker searches",
            opt.lib_dir
        );
    }
    table
}

/// Log how the engine's imports were answered, and name the ones that were not.
fn report_table(opt: &Options, table: &symtab::SymbolTable) {
    let totals = table.totals();

    tracing::debug!(
        target: "linker",
        "symbol table: {} cordial, {} host, {} stub, {} total across {} libraries",
        totals.cordial,
        totals.host,
        totals.stub,
        totals.cordial + totals.host + totals.stub,
        table.libraries.len()
    );
    for (lib, s) in &table.stats {
        tracing::debug!(
            target: "linker",
            "{lib:<20} cordial={:<4} host={:<5} stub={}",
            s.cordial, s.host, s.stub
        );
    }
    for missing in &table.missing_host_libs {
        tracing::warn!(target: "linker", "host {missing} unavailable; its symbols are stubbed");
    }

    // Both of these are empty on a build whose imports the checked-in list
    // already covers, so anything printed here is news. One line each while the
    // load can go on: a healthy build has twenty of the first and four of the
    // second, and a warning on every launch is one nobody reads.
    if !table.beyond_stub_table.is_empty() {
        let names: Vec<&str> = table.beyond_stub_table.iter().map(|(symbol, _)| symbol.as_str()).collect();
        tracing::info!(
            target: "linker",
            "{} imports are not in docs/analysis/undefined-symbols.tsv and are answered anyway: {}",
            names.len(),
            names.join(", ")
        );
    }
    for (symbol, library) in &table.beyond_stub_table {
        // Cordial's own implementations reach this list too when the TSV
        // predates them, and "from the host" would then misname the answer.
        let by_cordial = table.libraries.get(library).is_some_and(|entries| {
            entries.iter().any(|e| e.symbol == symbol.as_str() && e.source == symtab::Source::Cordial)
        });
        let whence = if by_cordial { "implemented by Cordial" } else { "resolved from the host" };
        tracing::debug!(target: "linker", "{symbol}: {whence} under {library}");
    }
    let (weak, strong): (Vec<_>, Vec<_>) =
        table.unprovidable.iter().partition(|u| u.binding == cordial_runtime::elf::Binding::Weak);
    if !weak.is_empty() {
        let names: Vec<&str> = weak.iter().map(|u| u.symbol.as_str()).collect();
        tracing::info!(
            target: "linker",
            "{} weak imports have no answer and resolve to zero, which the load allows: {}",
            names.len(),
            names.join(", ")
        );
    }
    for u in &strong {
        tracing::error!(target: "linker", "nothing answers {}: {}", u.symbol, u.why);
    }
    if !strong.is_empty() {
        tracing::error!(
            target: "linker",
            "the load will fail on the first of these {} symbols. This is a Roblox build needing \
             something Cordial does not have; see .github/ISSUE_TEMPLATE/roblox_update.yml",
            strong.len()
        );
    }

    if opt.verbose {
        for (lib, entries) in &table.libraries {
            for e in entries {
                println!("  {lib:<20} {:<44} {}", e.symbol, e.source.label());
            }
        }
    }
}

/// `--window` and `--gl-probe`: Cordial's own test pattern through the table.
fn run_gl_probes(opt: &Options, table: &symtab::SymbolTable) -> Result<(), ExitCode> {
    if let Some(secs) = opt.window_seconds {
        match cordial_runtime::android::gl::probe_window(table, secs) {
            Ok(r) => {
                println!("\nGL probe rendered into a real window (this is a test pattern, not Roblox):");
                println!("  renderer  {}", r.renderer);
                println!("  version   {}", r.version);
                println!("  readback  {:02x?}", r.pixel);
            }
            Err(e) => {
                eprintln!("\nwindow render failed: {e}");
                return Err(ExitCode::FAILURE);
            }
        }
    }

    if opt.gl_probe {
        match cordial_runtime::android::gl::probe(table) {
            Ok(r) => {
                println!("\nGLES2 context is live:");
                println!("  vendor    {}", r.vendor);
                println!("  renderer  {}", r.renderer);
                println!("  version   {}", r.version);
                println!("  readback  {:02x?} — drew and read it back", r.pixel);
            }
            Err(e) => {
                eprintln!("\nGL probe failed: {e}");
                return Err(ExitCode::FAILURE);
            }
        }
    }
    Ok(())
}

/// Start the linker and give it the table as a set of virtual libraries.
fn register_libraries(opt: &Options, table: &symtab::SymbolTable) -> Result<(), ExitCode> {
    tracing::debug!(target: "linker", "initialising bionic linker...");
    linker::init();

    for (name, entries) in &table.libraries {
        let symbols: Vec<(String, *mut std::ffi::c_void)> =
            entries.iter().map(|e| (e.symbol.to_string(), e.address)).collect();
        if let Err(e) = linker::register(name, &symbols) {
            tracing::error!(target: "linker", "failed to register {name}: {e}");
            return Err(ExitCode::FAILURE);
        }
    }
    tracing::debug!(target: "linker", "registered {} virtual libraries", table.libraries.len());

    if let Err(e) = linker::set_library_path(&opt.lib_dir) {
        tracing::error!(target: "linker", "bad --lib-dir: {e}");
        return Err(ExitCode::FAILURE);
    }
    tracing::debug!(target: "linker", "search path: {}", opt.lib_dir);
    Ok(())
}

fn open_library(opt: &Options) -> Result<(linker::Library, bool, Duration), ExitCode> {
    tracing::debug!(target: "linker", "loading {} ...", opt.library);

    // `CORDIAL_TIME_CTORS=1`: hold the constructors back and run them right
    // after, to put a clock around them on their own, since `dlopen` otherwise times
    // linking and construction as one. It is the native half of the M3
    // comparison in docs/vr/dynarmic-design.md §9.2 (the translator's half
    // is `--guest-arm64`'s own timing line), and needs patches/0003.
    let time_ctors = std::env::var_os("CORDIAL_TIME_CTORS").is_some();
    if time_ctors && !linker::defer_available() {
        tracing::error!(target: "linker", "CORDIAL_TIME_CTORS needs patches/0003, which this loader was built without");
        return Err(ExitCode::FAILURE);
    }
    if time_ctors {
        linker::defer_next_ctors(true);
    }

    let start = Instant::now();
    let result = linker::dlopen(&opt.library, linker::RTLD_NOW);
    let elapsed = start.elapsed();

    let lib = match result {
        Ok(lib) => lib,
        Err(e) => {
            tracing::error!(target: "linker", "LOAD FAILED after {:.0?}: {e}", elapsed);
            stubs::report();
            return Err(ExitCode::FAILURE);
        }
    };
    Ok((lib, time_ctors, elapsed))
}

/// `--jni-onload`: stand up a JavaVM and call `JNI_OnLoad`. Says whether it was
/// there to call; one that failed is logged and start-up goes on.
pub(crate) fn call_jni_onload(opt: &Options, engine: &Engine) -> Result<bool, ExitCode> {
    let Engine { lib, time_ctors, ctors_started } = *engine;
    let onload = lib.symbol("JNI_OnLoad");
    match onload {
        Some(p) => tracing::debug!(target: "jni", "JNI_OnLoad {p:p}"),
        None => tracing::warn!(target: "jni", "JNI_OnLoad not found"),
    }
    let (true, Some(p)) = (opt.jni_onload, onload) else { return Ok(false) };
    let vm = match linker::jni::create_vm() {
        Some(vm) => vm,
        None => {
            tracing::error!(target: "jni", "could not create a JavaVM");
            return Err(ExitCode::FAILURE);
        }
    };
    tracing::debug!(target: "jni", "JavaVM at {vm:p}; calling JNI_OnLoad");

    let onload_started = Instant::now();
    // SAFETY: `p` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    match unsafe { linker::jni::call_on_load(p) } {
        // JNI versions are 0x000M_000m; 0x00010006 is JNI_VERSION_1_6.
        Ok(rc) => {
            tracing::debug!(target: "jni", "JNI_OnLoad returned {rc:#x} = JNI {}.{}", rc >> 16, rc & 0xffff);
            if time_ctors {
                tracing::info!(
                    target: "linker",
                    "TIMING first constructor to JNI_OnLoad returning: {:.3?} (JNI_OnLoad {:.3?})",
                    ctors_started.elapsed(),
                    onload_started.elapsed()
                );
            }
        }
        Err(e) => {
            tracing::error!(target: "jni", "JNI_OnLoad failed: {e}");
            tracing::error!(
                target: "jni",
                "Roblox expects the Android bring-up sequence, not a bare \
                 JNI_OnLoad: a JavaVM, then \
                 GameActivity.initializeNativeCode called from Java with a real \
                 Activity. See docs/framework-api-inventory.md §3.3."
            );
        }
    }
    Ok(true)
}
