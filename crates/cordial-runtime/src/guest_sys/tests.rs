use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

fn rt() -> Arc<Runtime> {
    Runtime::new(cordial_guest::Options::default())
}

fn stub(rt: &Arc<Runtime>, name: &str) -> u64 {
    let (h, _) = handler(name, rt, &|_| None).unwrap_or_else(|| panic!("{name} has no thunk"));
    rt.register(name, h)
}

unsafe extern "C" {
    #[link_name = "pthread_join"]
    fn host_join(t: u64, out: *mut *mut c_void) -> c_int;
}

/// A stub is guest-callable code, so one can be a guest thread's start
/// routine: this one records the stack the thread's guest state got.
static SEEN_STACK: AtomicU64 = AtomicU64::new(0);

#[test]
fn pthread_create_honours_the_attr_stack_size_and_writes_the_handle_first() {
    let rt = rt();
    let create = stub(&rt, "pthread_create");
    let start = rt.register(
        "record",
        Box::new(|c| {
            let (lo, hi) = cordial_guest::thread_guest_stack().unwrap();
            SEEN_STACK.store(hi - lo, Ordering::SeqCst);
            c.set_x(0, 0x5eed);
            Ok(())
        }),
    );
    let mut attr = [0u64; 8];
    let mut handle = 0u64;
    // SAFETY: a glibc attr, as the guest's is on this host.
    unsafe {
        pthread_attr_init(attr.as_mut_ptr().cast());
        unsafe extern "C" {
            fn pthread_attr_setstacksize(a: *mut c_void, s: usize) -> c_int;
        }
        pthread_attr_setstacksize(attr.as_mut_ptr().cast(), 256 << 10);
    }
    let r = cordial_guest::guest_call(
        &rt,
        create,
        &[&mut handle as *mut u64 as u64, attr.as_ptr() as u64, start, 0],
        &[],
    )
    .unwrap();
    assert_eq!(r.x0, 0);
    assert_ne!(handle, 0);
    let mut out = std::ptr::null_mut();
    // SAFETY: a joinable thread just created.
    assert_eq!(unsafe { host_join(handle, &mut out) }, 0);
    assert_eq!(out as u64, 0x5eed);
    assert_eq!(SEEN_STACK.load(Ordering::SeqCst), 256 << 10);
}

#[test]
fn pthread_exit_returns_its_value_to_join() {
    let rt = rt();
    let create = stub(&rt, "pthread_create");
    let exit = stub(&rt, "pthread_exit");
    // The start routine is pthread_exit itself, entered with arg in x0.
    let mut handle = 0u64;
    let r =
        cordial_guest::guest_call(&rt, create, &[&mut handle as *mut u64 as u64, 0, exit, 0xfeed], &[]).unwrap();
    assert_eq!(r.x0, 0);
    let mut out = std::ptr::null_mut();
    // SAFETY: as above.
    assert_eq!(unsafe { host_join(handle, &mut out) }, 0);
    assert_eq!(out as u64, 0xfeed);
}

#[test]
fn epoll_events_cross_in_arm64s_layout() {
    unsafe extern "C" {
        fn epoll_create1(f: c_int) -> c_int;
        fn eventfd(v: u32, f: c_int) -> c_int;
        fn write(fd: c_int, b: *const c_void, n: usize) -> isize;
        fn close(fd: c_int) -> c_int;
    }
    let rt = rt();
    let (ctl, wait) = (stub(&rt, "epoll_ctl"), stub(&rt, "epoll_wait"));
    // SAFETY: plain syscalls on descriptors this test owns.
    let (ep, ev) = unsafe { (epoll_create1(0), eventfd(0, 0)) };
    // arm64's struct epoll_event: events, 4 bytes of padding, data.
    let mut g = [0u8; 16];
    g[..4].copy_from_slice(&1u32.to_ne_bytes()); // EPOLLIN
    g[4..8].copy_from_slice(&[0xaa; 4]);
    g[8..].copy_from_slice(&0x1122_3344_5566_7788u64.to_ne_bytes());
    let r = cordial_guest::guest_call(&rt, ctl, &[ep as u64, 1, ev as u64, g.as_ptr() as u64], &[]).unwrap();
    assert_eq!(r.x0 as i32, 0);
    // SAFETY: an 8-byte eventfd increment.
    unsafe { write(ev, &1u64 as *const u64 as *const c_void, 8) };
    let mut out = [0xffu8; 32];
    let r = cordial_guest::guest_call(&rt, wait, &[ep as u64, out.as_mut_ptr() as u64, 2, 0], &[]).unwrap();
    assert_eq!(r.x0 as i32, 1);
    assert_eq!(u32::from_ne_bytes(out[..4].try_into().unwrap()), 1);
    assert_eq!(&out[4..8], &[0; 4]);
    assert_eq!(u64::from_ne_bytes(out[8..16].try_into().unwrap()), 0x1122_3344_5566_7788);
    assert_eq!(&out[16..], &[0xff; 16], "only one event written");
    // SAFETY: closing this test's descriptors.
    unsafe {
        close(ev);
        close(ep);
    }
}

/// A disposition is kept and reported back exactly, and SIGKILL cannot
/// be caught.
#[test]
fn sigaction_is_recorded_and_reported_back() {
    let rt = rt();
    let sa = stub(&rt, "sigaction");
    let act = [0x0800_0004u64, 0xdead_beef, 1 << 9, 0];
    let mut old = [0u64; 4];
    let r = cordial_guest::guest_call(&rt, sa, &[10, act.as_ptr() as u64, 0], &[]).unwrap();
    assert_eq!(r.x0, 0);
    let r = cordial_guest::guest_call(&rt, sa, &[10, 0, old.as_mut_ptr() as u64], &[]).unwrap();
    assert_eq!(r.x0, 0);
    assert_eq!(old, act);
    let r = cordial_guest::guest_call(&rt, sa, &[9, act.as_ptr() as u64, 0], &[]).unwrap();
    assert_eq!(r.x0 as i32, -1);
}

#[test]
fn getnameinfo_flags_and_results_are_bionics() {
    let rt = rt();
    let gni = stub(&rt, "getnameinfo");
    // 127.0.0.1:80, with bionic's NI_NUMERICHOST|NI_NUMERICSERV (2|8).
    let mut sa = [0u8; 16];
    sa[..2].copy_from_slice(&2u16.to_ne_bytes());
    sa[2..4].copy_from_slice(&80u16.to_be_bytes());
    sa[4..8].copy_from_slice(&[127, 0, 0, 1]);
    let (mut host, mut serv) = ([0u8; 64], [0u8; 16]);
    let r = cordial_guest::guest_call(
        &rt,
        gni,
        &[sa.as_ptr() as u64, 16, host.as_mut_ptr() as u64, 64, serv.as_mut_ptr() as u64, 16, 2 | 8],
        &[],
    )
    .unwrap();
    assert_eq!(r.x0, 0);
    assert!(host.starts_with(b"127.0.0.1\0"));
    assert!(serv.starts_with(b"80\0"));
    // A flag bionic does not define is EAI_BADFLAGS, bionic's 3.
    let r = cordial_guest::guest_call(
        &rt,
        gni,
        &[sa.as_ptr() as u64, 16, host.as_mut_ptr() as u64, 64, 0, 0, 0x100],
        &[],
    )
    .unwrap();
    assert_eq!(r.x0, 3);
}

#[test]
fn each_arm64_syscall_is_mapped_once() {
    let mut seen = BTreeSet::new();
    for (a, _, n) in SYSCALLS {
        assert!(seen.insert(*a), "{n} ({a}) twice");
    }
    for (a, n) in OWN_ANSWER {
        assert!(seen.insert(*a), "{n} ({a}) is both passed through and owned");
    }
}

/// `mov x8, #nr; svc #0; ret`, the shape of the engine's own raw calls.
fn raw_call(nr: u32) -> cordial_guest::Mapping {
    let words = [0xd280_0008 | (nr << 5), 0xd400_0001, 0xd65f_03c0u32];
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    cordial_guest::Mapping::with_contents(&bytes, 0)
}

#[test]
fn raw_svc_stops_without_a_handler_and_is_answered_with_one() {
    let code = raw_call(172); // getpid
    let bare = rt();
    match guest_call(&bare, code.addr(), &[], &[]) {
        Err(Fault::Syscall { pc }) => assert_eq!(pc, code.addr() + 4),
        other => panic!("expected Fault::Syscall, got {other:?}"),
    }
    let rt = rt();
    rt.set_syscall_handler(raw_syscall());
    let r = guest_call(&rt, code.addr(), &[], &[]).unwrap();
    assert_eq!(r.x0, std::process::id() as u64);
    // A number with no translation is the kernel's ENOSYS, as -38 in x0.
    let unknown = raw_call(999);
    assert_eq!(guest_call(&rt, unknown.addr(), &[], &[]).unwrap().x0 as i64, -38);
    assert_eq!(rt.syscall_count(), 2);
}

#[test]
fn raw_rt_sigaction_is_the_virtual_table_in_the_kernels_layout() {
    // Kernel arm64 layout: handler, flags, restorer, mask.
    let act: [u64; 4] = [0x1234_5678, 0x0400_0004, 0x9abc, 1 << 9];
    let mut old = [0u64; 4];
    let r = arm64_syscall(134, [12, &act as *const _ as u64, 0, 8, 0, 0], 0).unwrap().unwrap();
    assert_eq!(r, 0);
    // bionic's, as the sigaction import reads it back: flags, handler, mask, restorer.
    let mut bionic = [0u64; 4];
    guest_sigaction(12, std::ptr::null(), &mut bionic).unwrap();
    assert_eq!(bionic, [0x0400_0004, 0x1234_5678, 1 << 9, 0x9abc]);
    arm64_syscall(134, [12, 0, &mut old as *mut _ as u64, 8, 0, 0], 0).unwrap().unwrap();
    assert_eq!(old, act);
    // A sigset size other than arm64's 8 is EINVAL, as the kernel says.
    assert_eq!(arm64_syscall(134, [12, 0, 0, 16, 0, 0], 0).unwrap(), Some(-22));
    // Thread creation is refused, never made.
    assert_eq!(arm64_syscall(220, [0; 6], 0).unwrap(), Some(-38));
    assert!(matches!(arm64_syscall(94, [3, 0, 0, 0, 0, 0], 0), Err(Fault::Exit { status: 3, .. })));
}

#[test]
fn raw_openat_and_fstatfs_answer_as_the_kernel_does() {
    unsafe extern "C" {
        #[link_name = "open"]
        fn host_open(p: *const std::ffi::c_char, f: c_int, ...) -> c_int;
    }
    // Relative to a directory the test opened, which is the host's
    // openat: the native path layer is only linked in a real client.
    // SAFETY: a literal path.
    let root = unsafe { host_open(c"/".as_ptr(), 0) } as u64;
    let path = c"proc/self/maps";
    let fd = arm64_syscall(56, [root, path.as_ptr() as u64, 0, 0, 0, 0], 0).unwrap().unwrap();
    assert!(fd >= 0, "openat -> {fd}");
    let mut buf = [0u64; 15]; // arm64's struct statfs, 120 bytes
    assert_eq!(arm64_syscall(44, [fd as u64, buf.as_mut_ptr() as u64, 0, 0, 0, 0], 0).unwrap(), Some(0));
    assert_eq!(buf[0], 0x9fa0, "f_type is PROC_SUPER_MAGIC");
    assert_eq!(arm64_syscall(57, [fd as u64, 0, 0, 0, 0, 0], 0).unwrap(), Some(0));
    // O_DIRECTORY is 0o40000 on arm64 and 0o200000 on x86-64: renumbered,
    // so opening a file with it fails as ENOTDIR rather than succeeding.
    let r = arm64_syscall(56, [root, path.as_ptr() as u64, 0o40000, 0, 0, 0], 0).unwrap().unwrap();
    assert_eq!(r, -20);
    // Asked of `openat_via` directly: `NATIVE_OPEN` is process-wide, and any
    // test that links a guest library sets it.
    let cwd = crate::guest_libc::openat_via("open", None, -100, c"/x".as_ptr() as u64, 0, 0);
    assert!(cwd.is_err());
}
