//! A crash describes itself and still ends the process the way it would have
//! (ADR-078). Every scenario kills its process, so each runs this test binary
//! again as a child.
#![allow(unsafe_code)]

use std::ffi::{c_int, c_ulong, c_void};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus};

fn child(scenario: &str) -> (ExitStatus, String) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child", "--nocapture", "--test-threads=1"])
        .env("CORDIAL_CRASH_SCENARIO", scenario)
        .env_remove("RUST_BACKTRACE")
        .output()
        .unwrap();
    (out.status, String::from_utf8_lossy(&out.stderr).into_owned())
}

/// The report for `scenario`, which must have died of `signal`.
fn crash(scenario: &str, signal: c_int) -> String {
    let (status, err) = child(scenario);
    assert_eq!(status.signal(), Some(signal), "{status:?}\n{err}");
    assert_eq!(err.matches("*** Cordial crashed: ").count(), 1, "{err}");
    assert!(err.contains("*** end of crash report ***"), "{err}");
    // The session file is redacted, and a line it took for `key: value` would
    // lose the value.
    let redactor = launcher::log_export::Redactor::default();
    assert_eq!(redactor.redact(&err), err);
    err
}

#[inline(never)]
fn read_null() {
    // SAFETY: none; faulting is the point, in a child process.
    unsafe { std::ptr::read_volatile(std::ptr::null::<u64>().wrapping_add(2)) };
}

#[allow(unconditional_recursion)]
#[inline(never)]
fn deep(n: u64) -> u64 {
    let a = [n; 64];
    std::hint::black_box(&a);
    deep(n + 1) + a[0]
}

/// Not a test on its own: the body of each scenario, run in a child.
#[test]
fn crash_child() {
    let Ok(scenario) = std::env::var("CORDIAL_CRASH_SCENARIO") else { return };
    cordial_log::init(false);
    if scenario != "unreported" {
        cordial_runtime::crash_handler::install();
        cordial_runtime::old_cpu::install().unwrap();
    }
    match scenario.as_str() {
        "unreported" => read_null(),
        "null" => {
            // The second character is not UTF-8, which the launcher's reader
            // stops at.
            // SAFETY: a NUL-terminated name.
            unsafe { libc::prctl(libc::PR_SET_NAME, c"R\xffX Worker".as_ptr()) };
            read_null();
        }
        "abort" => std::process::abort(),
        // SAFETY: none; as above.
        #[cfg(target_arch = "x86_64")]
        "trap" => unsafe { std::arch::asm!("int3") },
        // SAFETY: none; as above.
        #[cfg(target_arch = "x86_64")]
        "illegal" => unsafe { std::arch::asm!("ud2") },
        // SAFETY: plain libc calls.
        "sent" => unsafe {
            libc::kill(libc::getpid(), libc::SIGSEGV);
            // Another thread may be the one that gets it.
            libc::sleep(10);
        },
        "out-of-time" => {
            let limit = libc::rlimit { rlim_cur: 1, rlim_max: libc::RLIM_INFINITY };
            // SAFETY: a plain syscall with a live rlimit.
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_CPU, &limit) }, 0);
            let began = std::time::Instant::now();
            while began.elapsed().as_secs() < 60 {
                std::hint::spin_loop();
            }
        }
        "overflow" => {
            std::hint::black_box(deep(0));
        }
        "engine-overflow" => {
            extern "C" fn start(_: *mut c_void) -> *mut c_void {
                std::hint::black_box(deep(0)) as *mut c_void
            }
            in_engine_thread(start);
        }
        "two" => {
            let threads = [(); 2].map(|()| std::thread::spawn(read_null));
            for thread in threads {
                let _ = thread.join();
            }
        }
        "threads" => {
            start_and_end_threads();
            std::process::exit(0);
        }
        "panic" => panic!("on purpose"),
        // What the arm64 translator does to the handler it finds. The guest
        // code is one `ret`.
        #[cfg(all(feature = "vr", target_arch = "x86_64"))]
        "jit" => {
            let rt = cordial_guest::Runtime::new(cordial_guest::Options::default());
            let code = cordial_guest::Mapping::with_contents(&0xd65f_03c0u32.to_le_bytes(), 0x1000);
            assert_eq!(cordial_guest::guest_call(&rt, code.addr(), &[7], &[]).unwrap().x0, 7);
            read_null();
        }
        other => panic!("no scenario {other}"),
    }
    eprintln!("scenario {scenario} did not end the process");
    std::process::exit(99);
}

/// Run `start` the way the engine starts its threads, and wait for it.
fn in_engine_thread(start: extern "C" fn(*mut c_void) -> *mut c_void) {
    unsafe extern "C" {
        fn cordial_pthread_create(
            thread: *mut c_ulong,
            attr: *const c_void,
            start: extern "C" fn(*mut c_void) -> *mut c_void,
            arg: *mut c_void,
        ) -> c_int;
    }
    let mut thread: c_ulong = 0;
    // SAFETY: a null attr is the default, and `start` has the right signature.
    assert_eq!(unsafe { cordial_pthread_create(&mut thread, std::ptr::null(), start, std::ptr::null_mut()) }, 0);
    // SAFETY: `thread` was just created and is joined once.
    assert_eq!(unsafe { libc::pthread_join(thread, std::ptr::null_mut()) }, 0);
}

#[test]
fn a_fault_names_the_signal_the_thread_and_the_place() {
    let err = crash("null", libc::SIGSEGV);
    assert!(err.contains("SIGSEGV (signal 11, code 1), address 0x10 ***"), "{err}");
    assert!(err.contains("\"R?X Worker\""), "{err}");
    let exe = std::env::current_exe().unwrap();
    let exe = exe.file_name().unwrap().to_str().unwrap();
    assert!(err.contains(&format!("\n    at {exe}+0x")), "{err}");
    assert!(err.contains("code addresses on its stack"), "{err}");
}

#[test]
fn a_reported_crash_leaves_a_core_dump_whenever_an_unreported_one_does() {
    let (control, err) = child("unreported");
    assert_eq!(control.signal(), Some(libc::SIGSEGV), "{err}");
    assert!(!err.contains("Cordial crashed"), "{err}");
    assert_eq!(child("null").0.core_dumped(), control.core_dumped());
}

#[test]
fn an_abort_is_reported() {
    assert!(crash("abort", libc::SIGABRT).contains("SIGABRT (signal 6"));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn a_trap_ends_the_process_though_its_instruction_is_over() {
    assert!(crash("trap", libc::SIGTRAP).contains("no address given"));
}

/// On a processor without SSE4.2 this goes through `old_cpu`, which holds
/// `SIGILL` and has to hand it back.
#[cfg(target_arch = "x86_64")]
#[test]
fn an_illegal_instruction_is_reported() {
    assert!(crash("illegal", libc::SIGILL).contains("SIGILL (signal 4"));
}

/// Rust's own handler returns from this one and the process lives on.
#[test]
fn a_signal_somebody_sent_is_named_and_not_survived() {
    assert!(crash("sent", libc::SIGSEGV).contains("sent by process "));
}

/// The kernel puts the limit up by a second as it sends the signal.
#[test]
fn running_out_of_processor_time_is_reported_with_the_limits() {
    let err = crash("out-of-time", libc::SIGXCPU);
    assert!(err.contains("SIGXCPU (signal 24, code 128), no address given; thread not realtime; "), "{err}");
    assert!(err.contains("limits process soft 2 s hard none, realtime thread soft "), "{err}");
}

#[test]
fn a_stack_overflow_is_reported_and_still_named_by_rust() {
    let err = crash("overflow", libc::SIGABRT);
    assert!(err.contains("SIGSEGV (signal 11"), "{err}");
    assert!(err.contains("has overflowed its stack"), "{err}");
}

#[test]
fn a_stack_overflow_on_an_engine_thread_is_reported() {
    let (status, err) = child("engine-overflow");
    assert!(err.contains("SIGSEGV (signal 11") && err.contains("*** end of crash report ***"), "{status:?}\n{err}");
    assert!(status.signal().is_some(), "{status:?}\n{err}");
}

#[test]
fn two_threads_crashing_at_once_give_one_whole_report() {
    crash("two", libc::SIGSEGV);
}

#[cfg(all(feature = "vr", target_arch = "x86_64"))]
#[test]
fn a_fault_after_the_arm64_translator_took_sigsegv_is_reported() {
    crash("jit", libc::SIGSEGV);
}

#[test]
fn a_panic_prints_its_backtrace() {
    let (_, err) = child("panic");
    assert!(err.contains("panicked at") && err.contains("on purpose"), "{err}");
    assert!(err.contains("crash_child"), "{err}");
}

/// The engine starts and ends threads all the time, so what each is given has
/// to go back when it ends. In a child, because another test's thread can grow
/// this process by 64 MiB of malloc arena.
#[test]
fn an_engine_threads_signal_stack_is_freed_with_it() {
    let (status, err) = child("threads");
    assert!(status.success(), "{status:?}\n{err}");
}

fn start_and_end_threads() {
    extern "C" fn start(_: *mut c_void) -> *mut c_void {
        // SAFETY: a zeroed stack_t is valid, and this only queries.
        let stack = unsafe {
            let mut stack: libc::stack_t = std::mem::zeroed();
            libc::sigaltstack(std::ptr::null(), &mut stack);
            stack
        };
        assert_eq!((stack.ss_flags & libc::SS_DISABLE, stack.ss_size), (0, 64 * 1024));
        std::ptr::null_mut()
    }
    let pages = || -> usize {
        std::fs::read_to_string("/proc/self/statm").unwrap().split(' ').next().unwrap().parse().unwrap()
    };
    in_engine_thread(start);
    let before = pages();
    for _ in 0..2000 {
        in_engine_thread(start);
    }
    // Leaked, they would be 2000 of 16 pages.
    assert!(pages() < before + 2000 * 16 / 2, "{before} pages before, {} after", pages());
}
