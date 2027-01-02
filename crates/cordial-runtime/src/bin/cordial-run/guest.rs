//! `--guest-arm64`: the Quest build's arm64 engine, run by the translator.

use std::process::ExitCode;
use std::time::Instant;

use cordial_native as linker;
use cordial_runtime::symtab;

use crate::args::Options;

/// A VR start that ended before the guest ran, for log reports, which leave stderr out
/// (ADR-101). It begins as `cordial_guest::stopped` does.
fn not_started(step: &str) -> ExitCode {
    tracing::error!(target: "xr", "VR guest stopped: {step}");
    ExitCode::FAILURE
}

/// Link the Quest build's arm64 `libroblox.so` for the translator, run its
/// constructors (the linker leaves them, `patches/0006`) and optionally
/// `JNI_OnLoad` (docs/vr/dynarmic-design.md §2).
pub(crate) fn guest_arm64_link(opt: &Options) -> Result<linker::Library, ExitCode> {
    use cordial_runtime::guest::link::{self, Answer};
    use std::collections::BTreeSet;

    let path = std::path::Path::new(&opt.lib_dir).join(&opt.library);
    let read = (|| -> std::io::Result<_> {
        Ok((
            cordial_runtime::elf::undefined_symbols(&path)?,
            cordial_runtime::elf::undefined_data_symbols(&path)?,
            cordial_runtime::elf::needed_libraries(&path)?,
        ))
    })();
    let (imports, data, needed) = match read {
        Ok(r) => r,
        Err(e) => {
            eprintln!("guest: cannot read {}: {e}", path.display());
            return Err(not_started("its library could not be read"));
        }
    };
    println!(
        "guest arm64: {} imports by {} ({} data), DT_NEEDED {}",
        imports.len(),
        opt.library,
        data.len(),
        needed.join(" ")
    );

    // Which implementation a dispatching stub calls is the native path's
    // choice, so the guest and the x86-64 engine get the same answer.
    let native = symtab::build(opt.host_libc, &imports);
    // TLS slot 5 and `__stack_chk_guard` must hold the same canary.
    //
    // LL/SC is an inline compare-and-swap, not exact under ABA;
    // `CORDIAL_GUEST_MONITOR=global` gets dynarmic's exclusive monitor at about a
    // quarter of the CPU (docs/vr/dynarmic-design.md §9.3).
    let monitor = match std::env::var("CORDIAL_GUEST_MONITOR").as_deref() {
        Ok("global") => cordial_guest::MonitorMode::Global,
        _ => cordial_guest::MonitorMode::Ignore,
    };
    // Each Jit's code cache, reserved and committed as it fills. Start-up outgrew
    // 64 MiB on the main thread's Jit (§9.3).
    let code_cache = std::env::var("CORDIAL_GUEST_CODE_CACHE_MIB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(cordial_guest::Options::default().code_cache, |m| m << 20);
    // `CORDIAL_GUEST_UNSAFE_FP=nan,recip,fma`: dynarmic's inexact FP
    // optimisations, for measuring (M7). Off unless named.
    let unsafe_fp = std::env::var("CORDIAL_GUEST_UNSAFE_FP")
        .unwrap_or_default()
        .split(',')
        .map(|f| match f {
            "nan" => cordial_guest::UNSAFE_FP_INACCURATE_NAN,
            "recip" => cordial_guest::UNSAFE_FP_REDUCED_ERROR,
            "fma" => cordial_guest::UNSAFE_FP_UNFUSE_FMA,
            _ => 0,
        })
        .fold(0, |a, b| a | b);
    if unsafe_fp != 0 {
        println!("guest unsafe FP optimisations: {unsafe_fp:#x}");
    }
    let rt = cordial_guest::Runtime::new(cordial_guest::Options {
        stack_guard: cordial_runtime::bionic::stack_chk_guard(),
        code_cache,
        unsafe_fp,
        monitor,
        profile: std::env::var_os("CORDIAL_GUEST_PROFILE").is_some(),
        ..cordial_guest::Options::default()
    });
    // The engine executes `svc #0` itself as well as calling `syscall()`;
    // both get the same translation (guest/sys.rs).
    rt.set_syscall_handler(cordial_runtime::guest::sys::raw_syscall());
    println!("guest monitor: {monitor:?}");
    let omit: BTreeSet<String> = std::env::var("CORDIAL_GUEST_OMIT")
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let table = link::build(&rt, &native, &imports, &data, &needed, &omit);

    let (page, page_end) = rt.stub_page();
    println!("guest stub page: {page:#x}..{page_end:#x}");
    println!("guest symbol table, by answer:");
    for a in [
        Answer::Cordial,
        Answer::Host,
        Answer::Thunk,
        Answer::OpenXr,
        Answer::Stop,
        Answer::Data,
        Answer::WeakNull,
        Answer::Unanswered,
    ] {
        println!("  {:<12} {}", a.label(), table.count(a));
    }
    println!("guest virtual libraries:");
    for (lib, syms) in &table.libraries {
        let rows: Vec<_> = table.rows.iter().filter(|r| &r.library == lib).collect();
        let stops = rows.iter().filter(|r| r.answer == Answer::Stop).count();
        println!("  {lib:<26} {:>4} symbols, {stops} stop when called", syms.len());
    }
    for r in &table.rows {
        let loud = matches!(r.answer, Answer::Unanswered | Answer::WeakNull | Answer::Data);
        if opt.verbose || loud {
            let addr = table
                .libraries
                .get(&r.library)
                .and_then(|syms| syms.iter().find(|(n, _)| n == &r.symbol))
                .map_or(String::from("-"), |(_, a)| format!("{:p}", *a));
            println!("  {:<44} {:<12} {:<24} {:<16} {}", r.symbol, r.answer.label(), r.library, addr, r.note);
        }
    }

    println!("\ninitialising bionic linker for arm64 guests...");
    linker::init();
    if let Err(e) = linker::set_guest_machine(linker::EM_AARCH64) {
        eprintln!("guest: {e}");
        return Err(not_started("the linker has no arm64 support"));
    }
    for (name, syms) in &table.libraries {
        if let Err(e) = linker::register_guest(name, linker::EM_AARCH64, syms) {
            eprintln!("failed to register guest {name}: {e}");
            return Err(not_started("a library could not be registered"));
        }
    }
    println!("registered {} guest virtual libraries", table.libraries.len());
    if let Err(e) = linker::set_library_path(&opt.lib_dir) {
        eprintln!("bad --lib-dir: {e}");
        return Err(not_started("its folder was refused"));
    }

    println!("\nlinking {} ...", opt.library);
    let start = Instant::now();
    let lib = match linker::dlopen(&opt.library, linker::RTLD_NOW) {
        Ok(lib) => lib,
        Err(e) => {
            eprintln!("\nGUEST LINK FAILED after {:.0?}: {e}", start.elapsed());
            return Err(not_started("linking failed"));
        }
    };
    println!("\nLINKED in {:.0?}", start.elapsed());
    let (code_base, code_size) = lib.code_region();
    println!("  base       {:#x}", lib.base());
    println!("  code       {code_base:#x} + {code_size} bytes, mapped without PROT_EXEC");
    let Some(ctors) = linker::guest_ctors(lib) else {
        eprintln!("guest: the loader cannot say what the constructors are (patches/0006 absent)");
        return Err(not_started("no constructors found"));
    };
    println!(
        "  machine    {} ; DT_INIT {}, DT_INIT_ARRAY {} entries at {:p}",
        ctors.machine,
        if ctors.init_func.is_null() { "absent" } else { "present" },
        ctors.init_array_count,
        ctors.init_array
    );
    let code = guest_arm64_run(opt, &rt, lib, &ctors);
    if code.is_none() && opt.app_bridge {
        let apk = std::path::PathBuf::from(opt.apk.clone().unwrap_or_default());
        match cordial_runtime::guest::jni::install_symbol_filter(&rt, lib, &apk) {
            Ok(n) => println!("guest: {n} native method names declared in the APK's dex; host entries made on lookup"),
            Err(e) => {
                eprintln!("guest: cannot read the natives' descriptors: {e}");
                return Err(not_started("the APK's natives could not be read"));
            }
        }
        guest_stats_reporter(rt.clone());
    }
    // The stub page belongs to `rt`, and the linked library now points into
    // it for the rest of the process.
    std::mem::forget(rt);
    match code {
        None if opt.app_bridge => Ok(lib),
        None => Err(ExitCode::SUCCESS),
        Some(c) => Err(c),
    }
}

/// With `--app-bridge`, log the translator's state every ten seconds.
fn guest_stats_reporter(rt: std::sync::Arc<cordial_guest::Runtime>) {
    use std::sync::atomic::Ordering::Relaxed;
    // Nanoseconds one task of this process has been ready to run with no
    // processor free. 0 on a kernel without schedstats.
    fn task_queued(tid: i32) -> u64 {
        let s = std::fs::read_to_string(format!("/proc/self/task/{tid}/schedstat")).unwrap_or_default();
        s.split(' ').nth(1).and_then(|n| n.parse().ok()).unwrap_or(0)
    }
    // utime + stime of one task of this process, in clock ticks, and its name.
    fn task_cpu(tid: i32) -> Option<(u64, String)> {
        let s = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")).ok()?;
        let (l, r) = (s.find('(')?, s.rfind(')')?);
        let f: Vec<&str> = s[r + 2..].split(' ').collect();
        Some((f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?, s[l + 1..r].to_string()))
    }
    let _ = std::thread::Builder::new().name("guest-stats".into()).spawn(move || {
        let t0 = Instant::now();
        let mut last = (Instant::now(), 0u64);
        let mut ticks: std::collections::HashMap<i32, (u64, u64)> = std::collections::HashMap::new();
        let mut counts: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
        let mut last_ns = 0u64;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(10));
            let s = rt.stats();
            let calls = rt.svc_calls();
            let window = last.0.elapsed().as_secs_f64();
            let rate = (calls - last.1) as f64 / window;
            last = (Instant::now(), calls);
            // Per guest thread, CPU over the window as a percentage of one
            // core (CLK_TCK is 100 on Linux), and the time it was kept waiting
            // for one in the same unit.
            let mut cpu: Vec<(f64, f64, i32, String)> = Vec::new();
            let mut total = 0.0;
            for t in cordial_guest::guest_threads() {
                if let Some((now, name)) = task_cpu(t.tid) {
                    let queued = task_queued(t.tid);
                    let was = ticks.insert(t.tid, (now, queued)).unwrap_or((now, queued));
                    let pct = (now - was.0) as f64 / window;
                    total += pct;
                    cpu.push((pct, queued.saturating_sub(was.1) as f64 / 1e7 / window, t.tid, name));
                }
            }
            cpu.sort_by(|a, b| b.0.total_cmp(&a.0));
            let top: Vec<String> =
                cpu.iter().take(8).map(|(p, q, t, n)| format!("{n}/{t}={p:.1}% (queued {q:.1}%)")).collect();
            println!(
                "[guest] t={:.0}s jits={} guest-threads={} code-cache-resident={} KiB translated-insns={} \
                 svc-calls={} ({:.0}/s) host-entries={} emulated={} icache-ops={}",
                t0.elapsed().as_secs_f64(),
                s.jits_created.load(Relaxed),
                cordial_guest::guest_threads().len(),
                code_cache_resident_kib(),
                cordial_guest::translated_instructions(),
                calls,
                rate,
                cordial_guest::host_entry_count(),
                s.emulated.load(Relaxed),
                s.icache_ops.load(Relaxed),
            );
            println!("[guest] cpu over {window:.1}s: guest threads {total:.1}% of a core; busiest {}", top.join(" "));
            if let Some(frames) = cordial_runtime::guest::frame_time::report(std::time::Duration::from_secs_f64(window))
            {
                println!("[guest] {frames}");
            }
            // Stub calls per second in the window, busiest first. The counts
            // are kept whether or not CORDIAL_GUEST_PROFILE is set; profiling
            // adds the host-side time.
            let mut first: Vec<String> = Vec::new();
            let mut per: Vec<(String, f64)> = rt
                .call_counts()
                .into_iter()
                .map(|(n, k)| {
                    let was = counts.insert(n.clone(), k);
                    if was.is_none() {
                        first.push(n.clone());
                    }
                    (n, (k - was.unwrap_or(0)) as f64 / window)
                })
                .collect();
            // Every import the guest reaches is named once, when first seen,
            // so a run records which of its answers were ever exercised --
            // an OpenXR honest failure or a Meta platform stop included.
            first.sort();
            println!("[guest] first called in this window ({}): {}", first.len(), first.join(" "));
            if (t0.elapsed().as_secs() / 10).is_multiple_of(6) {
                cordial_runtime::guest::libc::report();
            }
            per.sort_by(|a, b| b.1.total_cmp(&a.1));
            let top: Vec<String> = per.iter().take(8).map(|(n, r)| format!("{n}={r:.0}/s")).collect();
            println!("[guest] most called: {}", top.join(" "));
            if rt.options().profile {
                let ns = s.svc_nanos.load(Relaxed);
                println!(
                    "[guest] host side of stub calls: {:.1}% of a core in the window",
                    (ns - last_ns) as f64 / 1e9 / window * 100.0
                );
                last_ns = ns;
            }
        }
    });
}

/// `--guest-arm64`, after the link: the engine's constructors in linker
/// order, then `JNI_OnLoad` with `--jni-onload` (docs/vr/dynarmic-design.md
/// M3), all on this thread's guest Jit.
fn guest_arm64_run(
    opt: &Options,
    rt: &std::sync::Arc<cordial_guest::Runtime>,
    lib: linker::Library,
    ctors: &linker::GuestCtors,
) -> Option<ExitCode> {
    use cordial_runtime::guest::jni;

    let base = lib.base() as u64;
    cordial_guest::set_library(base..lib.code_region().0 as u64 + lib.code_region().1 as u64);
    let report = |what: &str, f: &cordial_guest::Fault| {
        cordial_guest::stopped(rt, what, f);
        eprintln!("\nGUEST STOPPED in {what}: {f:?}");
        for c in cordial_guest::last_fault_context() {
            let off = |a: u64| {
                if a >= base && a < base + lib.code_region().1 as u64 + (lib.code_region().0 as u64 - base) {
                    format!("{a:#x} (libroblox+{:#x})", a - base)
                } else if let Some(n) = rt.stub_name(a & !15) {
                    format!("{a:#x} (stub {n})")
                } else {
                    format!("{a:#x}")
                }
            };
            eprintln!("  pc {}  lr {}  sp {:#x}", off(c.pc), off(c.lr), c.sp);
            for (i, r) in c.frames.iter().enumerate() {
                eprintln!("    #{i} {}", off(*r));
            }
        }
        cordial_runtime::guest::libc::report();
    };

    // bionic's call_array order, skipping 0 and -1, as f(argc, argv, envp), which
    // are 0 and null here as on the native path.
    let mut list: Vec<u64> = Vec::new();
    if !ctors.init_func.is_null() {
        list.push(ctors.init_func as u64);
    }
    for i in 0..ctors.init_array_count {
        // SAFETY: the linker's own init_array pointer and count for `lib`.
        list.push(unsafe { *ctors.init_array.add(i) } as u64);
    }
    let skipped = list.iter().filter(|&&f| f == 0 || f == u64::MAX).count();
    println!("\nrunning {} guest constructors ({skipped} null or -1, skipped as bionic does)...", list.len() - skipped);
    let t0 = Instant::now();
    for (i, &f) in list.iter().enumerate() {
        if f == 0 || f == u64::MAX {
            continue;
        }
        if let Err(e) = cordial_guest::guest_call(rt, f, &[0, 0, 0], &[]) {
            report(&format!("constructor {i} of {} at libroblox+{:#x}", list.len(), f - base), &e);
            return Some(ExitCode::FAILURE);
        }
    }
    let t_ctors = t0.elapsed();
    println!("CONSTRUCTORS DONE: {} run in {:.3?}", list.len() - skipped, t_ctors);

    // With `--app-bridge` the bring-up calls `JNI_OnLoad` itself, through the
    // same host entry as every other native.
    if opt.app_bridge {
        return None;
    }
    if opt.jni_onload {
        let Some(onload) = lib.symbol("JNI_OnLoad") else {
            eprintln!("JNI_OnLoad not found");
            return Some(not_started("JNI_OnLoad not found"));
        };
        let Some(host_vm) = linker::jni::create_vm() else {
            eprintln!("could not create a JavaVM");
            return Some(not_started("could not create a JavaVM"));
        };
        let vm = match jni::guest_vm(rt, host_vm as u64) {
            Ok(vm) => vm,
            Err(e) => {
                eprintln!("guest JNI: {e}");
                return Some(ExitCode::FAILURE);
            }
        };
        println!("\nguest JavaVM at {vm:#x}; calling JNI_OnLoad at libroblox+{:#x}", onload as u64 - base);
        let t1 = Instant::now();
        // `CORDIAL_GUEST_TRACE_SVC=1`: every stub call from JNI_OnLoad on.
        if std::env::var_os("CORDIAL_GUEST_TRACE_SVC").is_some() {
            cordial_guest::set_trace(true);
        }
        let r = cordial_guest::guest_call(rt, onload as u64, &[vm, 0], &[]);
        let t_onload = t1.elapsed();
        match r {
            Ok(r) => {
                let rc = r.x0 as u32;
                println!("JNI_OnLoad returned {rc:#x} = JNI {}.{}", rc >> 16, rc & 0xffff);
            }
            Err(e) => {
                report("JNI_OnLoad", &e);
                return Some(ExitCode::FAILURE);
            }
        }
        println!("guest natives registered: {}", jni::registered_natives());
        println!(
            "TIMING first constructor to JNI_OnLoad returning: {:.3?} (constructors {:.3?}, JNI_OnLoad {:.3?})",
            t0.elapsed(),
            t_ctors,
            t_onload
        );
        if let Some(path) = &opt.dump_classes {
            match linker::jni::dump_classes(path) {
                Ok(()) => println!("  Java classes Roblox reached for -> {path}"),
                Err(e) => eprintln!("  class dump failed: {e}"),
            }
        }
    }

    let s = rt.stats();
    println!(
        "guest: {} Jits created ({} on this thread), {} guest instructions translated, {} guest-to-host \
         calls, {} host entries, anonymous executable memory resident {} KiB (code caches of {} MiB \
         reserved per Jit)",
        s.jits_created.load(std::sync::atomic::Ordering::Relaxed),
        cordial_guest::thread_jit_count(),
        cordial_guest::translated_instructions(),
        rt.svc_calls(),
        cordial_guest::host_entry_count(),
        code_cache_resident_kib(),
        rt.options().code_cache >> 20
    );
    if rt.options().profile {
        println!(
            "guest profile: {:.3?} on the host side of stub calls, exclusive of guest code they ran",
            std::time::Duration::from_nanos(s.svc_nanos.load(std::sync::atomic::Ordering::Relaxed))
        );
    }
    let counts = rt.call_counts();
    let jni: Vec<String> = counts
        .iter()
        .filter(|(n, _)| n.starts_with("JNIEnv::") || n.starts_with("JavaVM::"))
        .map(|(n, k)| format!("{n}={k}"))
        .collect();
    let top: Vec<String> = counts.iter().take(12).map(|(n, k)| format!("{n}={k}")).collect();
    println!("guest stubs called: {} distinct; most called: {}", counts.len(), top.join(" "));
    if opt.verbose {
        let all: Vec<String> = counts.iter().map(|(n, k)| format!("{n}={k}")).collect();
        println!("guest stubs called, all: {}", all.join(" "));
    }
    println!("guest JNI calls: {}", if jni.is_empty() { "none".into() } else { jni.join(" ") });
    cordial_runtime::guest::libc::report();
    None
}

/// Resident KiB in anonymous executable mappings: dynarmic's code caches plus the
/// host-entry page. dynarmic has no accessor.
fn code_cache_resident_kib() -> u64 {
    let Ok(smaps) = std::fs::read_to_string("/proc/self/smaps") else { return 0 };
    let mut total = 0;
    let mut in_cache = false;
    for line in smaps.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let Some(first) = f.first() else { continue };
        if let Some((a, b)) = first.split_once('-')
            && u64::from_str_radix(a, 16).is_ok()
            && u64::from_str_radix(b, 16).is_ok()
        {
            in_cache = f.get(1).is_some_and(|p| p.contains('x')) && f.len() == 5;
            continue;
        }
        if in_cache && *first == "Rss:" {
            total += f.get(1).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        }
    }
    total
}
