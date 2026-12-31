//! bionic's pthread surface, answered here rather than by a host library or a
//! stub. A type laid out differently in the two libcs is *wrapped* (the bionic
//! object becomes a handle to a real glibc object on the heap); one laid out the
//! same is *forwarded* to the host, because a generated stub would be fatal for
//! `pthread_once` and thread-specific data.
//!
//! Sizes in bytes, from this tree's bionic headers and glibc 2.43:
//!
//! | type                  | bionic (x86_64) | glibc (x86_64) | bionic (aarch64) | glibc (aarch64) | treatment |
//! |-----------------------|----------------:|---------------:|------------------:|------------------:|-|
//! | `pthread_mutex_t`     |              40 |             40 |                 40 |         **48** | passthrough on x86_64, **wrapped on aarch64** |
//! | `pthread_rwlock_t`    |              56 |             56 |                 56 |             56 | passthrough |
//! | `pthread_attr_t`      |              56 |             56 |                 56 |         **64** | passthrough on x86_64, **wrapped on aarch64** |
//! | `pthread_once_t`      |               4 |              4 |                  4 |              4 | forwarded |
//! | `pthread_key_t`       |               4 |              4 |                  4 |              4 | forwarded |
//! | `pthread_cond_t`      |              48 |             48 |                 48 |             48 | wrapped, though the sizes agree |
//! | **`sem_t`**           |          **16** |         **32** |             **16** |         **32** | **wrapped** |
//!
//! The engine allocates at bionic's size, so glibc would write past the end of a
//! mismatched object. glibc's sizes vary by architecture, so measuring x86_64
//! says nothing about aarch64.
//!
//! A bionic static initialiser means `init` may never be called, so wrappers
//! initialise lazily; see `resolve_mutex` for the three mutex ones. On aarch64
//! `native/thread_trace.cpp`'s `cordial_pthread_create` calls back here to
//! translate `attr`. The pthread tests also run natively on aarch64 (Apple M2).
//!
//! The `pthread_cond_t` wrapper is not needed for size. It stays because it is
//! harmless (it writes only 12 bytes) and removing it changes every engine
//! `pthread_cond_wait`, which wants its own measurement.

use crate::ffi_util::{overlay_ref, store_out};
#[cfg(target_arch = "aarch64")]
use std::ffi::c_ulong;
use std::ffi::{c_int, c_uint, c_void};
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

/// Marks a wrapper whose backing object exists. Arbitrary, but distinctive in a
/// memory dump and impossible to reach by zero-initialisation.
const READY: u32 = 0xC0D1_A1FF;

const UNINIT: u32 = 0;
const INITIALISING: u32 = 1;

/// An overlay on bionic's 48-byte `pthread_cond_t`, which promises only four-byte
/// alignment, hence `u32` halves rather than a `u64` atomic (that would be
/// undefined behaviour). Only the first 12 bytes are ours.
#[repr(C)]
struct BionicCond {
    state: AtomicU32,
    real_lo: AtomicU32,
    real_hi: AtomicU32,
    _reserved: [u32; 9],
}

/// bionic's `sem_t`: `unsigned int count; int __reserved[3];`
#[repr(C)]
struct BionicSem {
    state: AtomicU32,
    real_lo: AtomicU32,
    real_hi: AtomicU32,
    _reserved: u32,
}

// glibc's implementations. These resolve to the host's libc at link time; our
// own wrappers are never exported, so there is no recursion.
unsafe extern "C" {
    fn pthread_cond_init(cond: *mut c_void, attr: *const c_void) -> c_int;
    fn pthread_cond_destroy(cond: *mut c_void) -> c_int;
    fn pthread_cond_wait(cond: *mut c_void, mutex: *mut c_void) -> c_int;
    fn pthread_cond_timedwait(cond: *mut c_void, mutex: *mut c_void, ts: *const c_void) -> c_int;
    fn pthread_cond_signal(cond: *mut c_void) -> c_int;
    fn pthread_cond_broadcast(cond: *mut c_void) -> c_int;

    fn sem_init(sem: *mut c_void, pshared: c_int, value: u32) -> c_int;
    fn sem_destroy(sem: *mut c_void) -> c_int;
    fn sem_post(sem: *mut c_void) -> c_int;
    fn sem_wait(sem: *mut c_void) -> c_int;
    fn sem_trywait(sem: *mut c_void) -> c_int;
}

// Needed only on aarch64 (module doc). On x86_64 `overrides()` never registers
// these, so the host's own keep resolving directly.
#[cfg(target_arch = "aarch64")]
unsafe extern "C" {
    fn pthread_mutex_init(mutex: *mut c_void, attr: *const c_void) -> c_int;
    fn pthread_mutex_destroy(mutex: *mut c_void) -> c_int;
    fn pthread_mutex_lock(mutex: *mut c_void) -> c_int;
    fn pthread_mutex_trylock(mutex: *mut c_void) -> c_int;
    fn pthread_mutex_unlock(mutex: *mut c_void) -> c_int;
    fn pthread_mutex_timedlock(mutex: *mut c_void, abstime: *const c_void) -> c_int;

    fn pthread_mutexattr_init(attr: *mut c_void) -> c_int;
    fn pthread_mutexattr_destroy(attr: *mut c_void) -> c_int;
    fn pthread_mutexattr_settype(attr: *mut c_void, kind: c_int) -> c_int;

    fn pthread_attr_init(attr: *mut c_void) -> c_int;
    fn pthread_attr_destroy(attr: *mut c_void) -> c_int;
    fn pthread_attr_setstacksize(attr: *mut c_void, stacksize: usize) -> c_int;
    fn pthread_attr_getstacksize(attr: *const c_void, stacksize: *mut usize) -> c_int;
    fn pthread_attr_setdetachstate(attr: *mut c_void, state: c_int) -> c_int;
    fn pthread_attr_getdetachstate(attr: *const c_void, state: *mut c_int) -> c_int;
    fn pthread_attr_setguardsize(attr: *mut c_void, guardsize: usize) -> c_int;
    fn pthread_attr_getguardsize(attr: *const c_void, guardsize: *mut usize) -> c_int;
    fn pthread_attr_setschedparam(attr: *mut c_void, param: *const c_void) -> c_int;
    fn pthread_attr_getschedparam(attr: *const c_void, param: *mut c_void) -> c_int;
    fn pthread_attr_setstack(attr: *mut c_void, stackaddr: *mut c_void, stacksize: usize) -> c_int;
    fn pthread_attr_getstack(attr: *const c_void, stackaddr: *mut *mut c_void, stacksize: *mut usize) -> c_int;
    fn pthread_getattr_np(thread: c_ulong, attr: *mut c_void) -> c_int;
}

/// Size of the heap allocation standing in for a glibc object. Generous on
/// purpose: it costs nothing and removes any chance of repeating the very bug
/// this module fixes if a libc grows its type.
const BACKING_SIZE: usize = 128;

fn alloc_backing() -> *mut c_void {
    let boxed: Box<[u8; BACKING_SIZE]> = Box::new([0u8; BACKING_SIZE]);
    Box::into_raw(boxed) as *mut c_void
}

/// SAFETY: `ptr` must have come from `alloc_backing` and not been freed.
unsafe fn free_backing(ptr: *mut c_void) {
    // SAFETY: `ptr` came from `alloc_backing` and has not been freed, per
    // this function's own contract, stated above.
    drop(unsafe { Box::from_raw(ptr as *mut [u8; BACKING_SIZE]) });
}

/// What `resolve` and `destroy_backing` need to know about a wrapper: its three
/// lazy-init words and the glibc destructor for the object behind them. In a
/// trait so the words and destructor cannot be mismatched at a call site.
trait Wrapper {
    fn state(&self) -> &AtomicU32;
    fn real_lo(&self) -> &AtomicU32;
    fn real_hi(&self) -> &AtomicU32;
    /// glibc's destroy for the object `resolve` created behind this wrapper.
    const DESTROY: unsafe extern "C" fn(*mut c_void) -> c_int;
}

macro_rules! wrapper {
    ($ty:ty, $destroy:ident) => {
        impl Wrapper for $ty {
            fn state(&self) -> &AtomicU32 {
                &self.state
            }
            fn real_lo(&self) -> &AtomicU32 {
                &self.real_lo
            }
            fn real_hi(&self) -> &AtomicU32 {
                &self.real_hi
            }
            const DESTROY: unsafe extern "C" fn(*mut c_void) -> c_int = $destroy;
        }
    };
}

wrapper!(BionicCond, pthread_cond_destroy);
wrapper!(BionicSem, sem_destroy);

/// Resolve the real object behind a wrapper, creating it on first use.
///
/// `init` is called exactly once, with the freshly allocated backing store.
/// Returns null if the wrapper's state is a value this file never wrote.
fn resolve<W: Wrapper>(w: &W, init: impl FnOnce(*mut c_void)) -> *mut c_void {
    let (state, real_lo, real_hi) = (w.state(), w.real_lo(), w.real_hi());
    // Fast path: a shared Acquire load avoids a write-intent LOCK CMPXCHG and
    // inter-core cache-line bouncing on every already-initialised cond/sem op.
    if state.load(Ordering::Acquire) == READY {
        let address = (real_lo.load(Ordering::Relaxed) as u64) | ((real_hi.load(Ordering::Relaxed) as u64) << 32);
        return address as usize as *mut c_void;
    }
    loop {
        match state.compare_exchange(UNINIT, INITIALISING, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                let backing = alloc_backing();
                init(backing);
                let address = backing as usize as u64;
                real_lo.store(address as u32, Ordering::Relaxed);
                real_hi.store((address >> 32) as u32, Ordering::Relaxed);
                state.store(READY, Ordering::Release);
                return backing;
            }
            Err(READY) => {
                let address =
                    (real_lo.load(Ordering::Relaxed) as u64) | ((real_hi.load(Ordering::Relaxed) as u64) << 32);
                return address as usize as *mut c_void;
            }
            Err(INITIALISING) => {
                // Another thread is between allocation and publication. This
                // window is a handful of instructions.
                std::hint::spin_loop();
            }
            Err(_) => {
                // Not a value we wrote. The object was not zero-initialised and
                // is not one of ours — most likely a real bug in the caller, but
                // treating it as uninitialised would leak and corrupt. Refuse.
                return std::ptr::null_mut();
            }
        }
    }
}

/// Tear down and free a wrapper's backing object, if it has one.
fn destroy_backing<W: Wrapper>(w: &W) {
    if w.state().swap(UNINIT, Ordering::AcqRel) == READY {
        let low = w.real_lo().swap(0, Ordering::AcqRel) as u64;
        let high = w.real_hi().swap(0, Ordering::Acquire) as u64;
        let p = (low | (high << 32)) as usize as *mut c_void;
        if !p.is_null() {
            // SAFETY: `p` was the backing object `resolve` created for this
            // wrapper type, so `W::DESTROY` is the destructor that matches it,
            // and the `state.swap` above already claimed it -- no other caller
            // can observe `READY` again for the same wrapper, so this is the
            // one place that destroys and frees it.
            unsafe {
                (W::DESTROY)(p);
                free_backing(p);
            }
        }
    }
}

/// An explicit init on an object we already wrapped replaces it, matching
/// glibc's "undefined behaviour, but do something sane" posture.
fn reinit<W: Wrapper>(w: &W, init: impl FnOnce(*mut c_void)) -> *mut c_void {
    destroy_backing(w);
    w.state().store(UNINIT, Ordering::Release);
    resolve(w, init)
}

/// 0 if `resolve` produced a backing object, EINVAL if it refused the wrapper.
fn status_of(backing: *mut c_void) -> c_int {
    if backing.is_null() {
        libc_einval()
    } else {
        0
    }
}

// ---------------------------------------------------------------- condition vars

/// # Safety
///
/// `cond` must point at storage at least as large as bionic's
/// `pthread_cond_t` (48 bytes; see [`BionicCond`]); `attr`, if non-null, must
/// point at a `pthread_condattr_t` the host's `pthread_cond_init` can read.
/// Both hold here: bionic code only ever hands this its own statically- or
/// explicitly-declared `pthread_cond_t` and `pthread_condattr_t`.
pub unsafe extern "C" fn cond_init(cond: *mut c_void, attr: *const c_void) -> c_int {
    // SAFETY: bionic's contract is a pointer to a 48-byte pthread_cond_t.
    let Some(c) = (unsafe { overlay_ref::<BionicCond>(cond) }) else {
        return libc_einval();
    };
    cond_init_on(c, attr)
}

fn cond_init_on(c: &BionicCond, attr: *const c_void) -> c_int {
    status_of(reinit(c, |p| {
        // SAFETY: `p` is a fresh BACKING_SIZE block, far larger than glibc's
        // `pthread_cond_t`; `attr` is null or the caller's condattr, per
        // `cond_init`'s own contract.
        unsafe { pthread_cond_init(p, attr) };
    }))
}

/// # Safety
/// `cond` is null or the caller's live bionic `pthread_cond_t`.
pub unsafe extern "C" fn cond_destroy(cond: *mut c_void) -> c_int {
    // SAFETY: as above.
    let Some(c) = (unsafe { overlay_ref::<BionicCond>(cond) }) else {
        return libc_einval();
    };
    destroy_backing(c);
    0
}

macro_rules! cond_op {
    ($name:ident, $glibc:ident) => {
        /// # Safety
        /// `cond` is null or the caller's live bionic `pthread_cond_t`.
        pub unsafe extern "C" fn $name(cond: *mut c_void) -> c_int {
            // SAFETY: bionic's contract is a pointer to a 48-byte pthread_cond_t.
            let Some(c) = (unsafe { overlay_ref::<BionicCond>(cond) }) else {
                return libc_einval();
            };
            on_cond(c, $glibc)
        }
    };
}

cond_op!(cond_signal, pthread_cond_signal);
cond_op!(cond_broadcast, pthread_cond_broadcast);

/// Run a glibc condition-variable operation on the real object behind `c`.
fn on_cond(c: &BionicCond, op: unsafe extern "C" fn(*mut c_void) -> c_int) -> c_int {
    let Some(backing) = cond_backing(c) else {
        return libc_einval();
    };
    // SAFETY: `backing` is the live glibc `pthread_cond_t` that `resolve`
    // created behind `c`, which is what every `op` passed here takes.
    unsafe { op(backing) }
}

/// # Safety
///
/// `cond` must be a bionic `pthread_cond_t` this module has already seen
/// (statically- or explicitly-initialised); `mutex` must point at a bionic
/// `pthread_mutex_t` (40 bytes). See [`wait_mutex`] for which object glibc is
/// actually handed.
pub unsafe extern "C" fn cond_wait(cond: *mut c_void, mutex: *mut c_void) -> c_int {
    // SAFETY: bionic's contract is a pointer to a 48-byte pthread_cond_t.
    let Some(c) = (unsafe { overlay_ref::<BionicCond>(cond) }) else {
        return libc_einval();
    };
    cond_wait_on(c, mutex)
}

fn cond_wait_on(c: &BionicCond, mutex: *mut c_void) -> c_int {
    let Some(backing) = cond_backing(c) else {
        return libc_einval();
    };
    let Some(mutex) = wait_mutex(mutex) else {
        return libc_einval();
    };
    // SAFETY: `backing` is the live glibc condvar behind `c`, and `mutex` is
    // glibc's own mutex: the bionic object itself on x86-64, where the two
    // layouts agree, and its backing object on aarch64.
    unsafe { pthread_cond_wait(backing, mutex) }
}

/// The mutex glibc's condition-variable wait should release and retake.
///
/// On aarch64 this must be the wrapper's backing object, never the bionic
/// `pthread_mutex_t`: glibc would unlock memory nobody locked while the real
/// mutex stayed held, the next wrapped operation would fail with EINVAL, and
/// libc++ would abort on an uncaught `system_error`.
fn wait_mutex(mutex: *mut c_void) -> Option<*mut c_void> {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: bionic's contract is a pointer to a 40-byte pthread_mutex_t.
        unsafe { overlay_ref::<BionicMutex>(mutex) }.and_then(mutex_backing)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        (!mutex.is_null()).then_some(mutex)
    }
}

/// # Safety
///
/// As [`cond_wait`], plus `abstime`, if non-null, must point at a
/// `struct timespec`, which is identical between the two libcs.
pub unsafe extern "C" fn cond_timedwait(cond: *mut c_void, mutex: *mut c_void, abstime: *const c_void) -> c_int {
    // SAFETY: bionic's contract is a pointer to a 48-byte pthread_cond_t.
    let Some(c) = (unsafe { overlay_ref::<BionicCond>(cond) }) else {
        return libc_einval();
    };
    cond_timedwait_on(c, mutex, abstime)
}

fn cond_timedwait_on(c: &BionicCond, mutex: *mut c_void, abstime: *const c_void) -> c_int {
    let Some(backing) = cond_backing(c) else {
        return libc_einval();
    };
    let Some(mutex) = wait_mutex(mutex) else {
        return libc_einval();
    };
    // SAFETY: as `cond_wait_on`; `struct timespec` is identical between the
    // two libcs, and `abstime` is the caller's, forwarded for glibc to read.
    unsafe { pthread_cond_timedwait(backing, mutex, abstime) }
}

fn cond_backing(c: &BionicCond) -> Option<*mut c_void> {
    let backing = resolve(c, |p| {
        // SAFETY: `p` is a fresh BACKING_SIZE block; null selects the default attributes.
        unsafe { pthread_cond_init(p, std::ptr::null()) };
    });
    (!backing.is_null()).then_some(backing)
}

// ------------------------------------------------------------------ semaphores

/// # Safety
/// `sem` is null or the caller's live bionic `sem_t`.
pub unsafe extern "C" fn semaphore_init(sem: *mut c_void, pshared: c_int, value: u32) -> c_int {
    // SAFETY: bionic's contract is a pointer to a 16-byte sem_t.
    let Some(s) = (unsafe { overlay_ref::<BionicSem>(sem) }) else {
        return libc_einval();
    };
    semaphore_init_on(s, pshared, value)
}

fn semaphore_init_on(s: &BionicSem, pshared: c_int, value: u32) -> c_int {
    status_of(reinit(s, |p| {
        // SAFETY: `p` is a fresh BACKING_SIZE block, far larger than glibc's `sem_t`.
        unsafe { sem_init(p, pshared, value) };
    }))
}

/// # Safety
/// `sem` is null or the caller's live bionic `sem_t`.
pub unsafe extern "C" fn semaphore_destroy(sem: *mut c_void) -> c_int {
    // SAFETY: as above.
    let Some(s) = (unsafe { overlay_ref::<BionicSem>(sem) }) else {
        return libc_einval();
    };
    destroy_backing(s);
    0
}

macro_rules! sem_op {
    ($name:ident, $glibc:ident) => {
        /// # Safety
        /// `sem` is null or the caller's live bionic `sem_t`.
        pub unsafe extern "C" fn $name(sem: *mut c_void) -> c_int {
            // SAFETY: bionic's contract is a pointer to a 16-byte sem_t.
            let Some(s) = (unsafe { overlay_ref::<BionicSem>(sem) }) else {
                return libc_einval();
            };
            on_sem(s, $glibc)
        }
    };
}

sem_op!(semaphore_post, sem_post);
sem_op!(semaphore_wait, sem_wait);
sem_op!(semaphore_trywait, sem_trywait);

/// Run a glibc semaphore operation on the real object behind `s`.
fn on_sem(s: &BionicSem, op: unsafe extern "C" fn(*mut c_void) -> c_int) -> c_int {
    // Unlike condition variables a semaphore has no static initialiser,
    // so reaching here uninitialised means sem_init was skipped. Create
    // a zero-count semaphore rather than crashing.
    let backing = resolve(s, |p| {
        // SAFETY: `p` is a fresh BACKING_SIZE block, far larger than glibc's `sem_t`.
        unsafe { sem_init(p, 0, 0) };
    });
    if backing.is_null() {
        return libc_einval();
    }
    // SAFETY: `backing` is the live glibc `sem_t` that `resolve` created behind `s`.
    unsafe { op(backing) }
}

// ------------------------------------------------------------------- mutexes
//
// aarch64 only: glibc's `pthread_mutex_t` is 48 bytes against bionic's 40. On
// x86_64 the host's implementation keeps resolving directly for this, the
// engine's hottest lock.

/// An overlay on bionic's 40-byte `pthread_mutex_t` (`int32_t __private[10]`),
/// shaped like `BionicCond`.
#[cfg(target_arch = "aarch64")]
#[repr(C)]
struct BionicMutex {
    state: AtomicU32,
    real_lo: AtomicU32,
    real_hi: AtomicU32,
    _reserved: [u32; 7],
}

#[cfg(target_arch = "aarch64")]
wrapper!(BionicMutex, pthread_mutex_destroy);

/// glibc's own mutex-type numbering. That bionic's uses the same integers is a
/// coincidence nothing relies on.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
const GLIBC_MUTEX_RECURSIVE: c_int = 1;
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
const GLIBC_MUTEX_ERRORCHECK: c_int = 2;

/// Which mutex type a bionic mutex's *untouched* `state` word asks for. Not
/// cfg'd to aarch64, so the translation can be tested on x86_64.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StaticMutexKind {
    Normal,
    Recursive,
    ErrorCheck,
}

impl StaticMutexKind {
    /// glibc's `PTHREAD_MUTEX_*` for this kind, or `None` for the default,
    /// which needs no attribute object at all.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    fn glibc_type(self) -> Option<c_int> {
        match self {
            StaticMutexKind::Normal => None,
            StaticMutexKind::Recursive => Some(GLIBC_MUTEX_RECURSIVE),
            StaticMutexKind::ErrorCheck => Some(GLIBC_MUTEX_ERRORCHECK),
        }
    }
}

/// bionic's three static initialisers, from `pthread_mutex.cpp`:
/// `(type & 3) << 14` for normal, recursive and error-checking. Nothing else can
/// be in this word before our wrapper has touched it.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
fn static_mutex_kind(raw: u32) -> Option<StaticMutexKind> {
    match raw {
        0 => Some(StaticMutexKind::Normal),
        0x4000 => Some(StaticMutexKind::Recursive),
        0x8000 => Some(StaticMutexKind::ErrorCheck),
        _ => None,
    }
}

/// Resolve a mutex's backing object, creating it from bionic's static pattern on
/// first touch. Like [`resolve`] but with three "not yet created" values, so that
/// a statically declared recursive mutex is recursive on its first lock.
#[cfg(target_arch = "aarch64")]
fn resolve_mutex(m: &BionicMutex) -> *mut c_void {
    loop {
        let raw = m.state.load(Ordering::Acquire);
        if raw == READY {
            let low = m.real_lo.load(Ordering::Relaxed) as u64;
            let high = m.real_hi.load(Ordering::Relaxed) as u64;
            return (low | (high << 32)) as usize as *mut c_void;
        }
        if raw == INITIALISING {
            // Another thread is between allocation and publication.
            std::hint::spin_loop();
            continue;
        }
        let Some(kind) = static_mutex_kind(raw) else {
            // Not one of the three static patterns and not our own
            // INITIALISING/READY markers -- either genuine corruption or a
            // caller that hand-wrote a bit pattern this shim was never told
            // about. Refuse rather than guess a type, the same posture
            // `resolve`'s own catch-all takes for cond/sem.
            return std::ptr::null_mut();
        };
        if m.state.compare_exchange(raw, INITIALISING, Ordering::AcqRel, Ordering::Acquire).is_err() {
            // Lost a race with another thread also resolving this mutex for
            // the first time; reobserve rather than assume who won.
            continue;
        }
        let backing = alloc_backing();
        // SAFETY: `backing` is BACKING_SIZE (128) bytes, comfortably larger
        // than glibc's real `pthread_mutex_t` (48 on aarch64) and its
        // `pthread_mutexattr_t` (a `long`-sized union on any LP64 host).
        unsafe {
            match kind.glibc_type() {
                None => {
                    pthread_mutex_init(backing, std::ptr::null());
                }
                Some(glibc_kind) => {
                    let mut attr_storage = [0u8; BACKING_SIZE];
                    let attr = attr_storage.as_mut_ptr() as *mut c_void;
                    pthread_mutexattr_init(attr);
                    pthread_mutexattr_settype(attr, glibc_kind);
                    pthread_mutex_init(backing, attr);
                    pthread_mutexattr_destroy(attr);
                }
            }
        }
        let address = backing as usize as u64;
        m.real_lo.store(address as u32, Ordering::Relaxed);
        m.real_hi.store((address >> 32) as u32, Ordering::Relaxed);
        m.state.store(READY, Ordering::Release);
        return backing;
    }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn mutex_init(mutex: *mut c_void, attr: *const c_void) -> c_int {
    // SAFETY: bionic's contract is a pointer to a 40-byte pthread_mutex_t.
    let Some(m) = (unsafe { overlay_ref::<BionicMutex>(mutex) }) else {
        return libc_einval();
    };
    mutex_init_on(m, attr)
}

#[cfg(target_arch = "aarch64")]
fn mutex_init_on(m: &BionicMutex, attr: *const c_void) -> c_int {
    // An explicit init replaces what we already wrapped. `attr` passes straight
    // through: the engine built it with the host's unintercepted
    // `pthread_mutexattr_*`, so it already holds glibc's encoding.
    status_of(reinit(m, |p| {
        // SAFETY: `p` is a fresh BACKING_SIZE block, far larger than glibc's
        // `pthread_mutex_t`; `attr` is null or the caller's mutexattr.
        unsafe { pthread_mutex_init(p, attr) };
    }))
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn mutex_destroy(mutex: *mut c_void) -> c_int {
    // SAFETY: as above.
    let Some(m) = (unsafe { overlay_ref::<BionicMutex>(mutex) }) else {
        return libc_einval();
    };
    destroy_backing(m);
    0
}

#[cfg(target_arch = "aarch64")]
fn mutex_backing(m: &BionicMutex) -> Option<*mut c_void> {
    let backing = resolve_mutex(m);
    (!backing.is_null()).then_some(backing)
}

/// The ten words of a mutex, as `report_mutex_failure` prints them.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
fn format_words(words: &[u32]) -> String {
    words.iter().map(|x| format!("{x:#010x}")).collect::<Vec<_>>().join(" ")
}

/// Say what a failing mutex operation saw, on stderr, every time. libc++ turns
/// any nonzero return into an uncaught `std::system_error` and a bare `abort()`,
/// so this is the only message. It costs nothing on the success path.
#[cfg(target_arch = "aarch64")]
fn report_mutex_failure(op: &str, mutex: *mut c_void, m: Option<&BionicMutex>, rc: c_int) {
    let words = m.map_or_else(
        || String::from("null"),
        |m| {
            let mut w = [0u32; 10];
            w[0] = m.state.load(Ordering::Relaxed);
            w[1] = m.real_lo.load(Ordering::Relaxed);
            w[2] = m.real_hi.load(Ordering::Relaxed);
            w[3..].copy_from_slice(&m._reserved);
            format_words(&w)
        },
    );
    eprintln!("[pthread] {op}({mutex:p}) -> {rc}; bionic words: {words}");
}

#[cfg(target_arch = "aarch64")]
macro_rules! mutex_op {
    ($name:ident, $glibc:ident) => {
        pub extern "C" fn $name(mutex: *mut c_void) -> c_int {
            // SAFETY: bionic's contract is a pointer to a 40-byte pthread_mutex_t.
            let m = unsafe { overlay_ref::<BionicMutex>(mutex) };
            on_mutex(m, mutex, stringify!($glibc), $glibc)
        }
    };
}

/// Run a glibc mutex operation on the real object behind `m`, reporting a
/// refusal or an error to stderr. `ptr` is the caller's pointer, only for the
/// report.
#[cfg(target_arch = "aarch64")]
fn on_mutex(
    m: Option<&BionicMutex>,
    ptr: *mut c_void,
    name: &str,
    op: unsafe extern "C" fn(*mut c_void) -> c_int,
) -> c_int {
    let Some(backing) = m.and_then(mutex_backing) else {
        report_mutex_failure(name, ptr, m, libc_einval());
        return libc_einval();
    };
    // SAFETY: `backing` is the live glibc `pthread_mutex_t` behind `m`, which
    // is what every `op` passed here takes.
    let rc = unsafe { op(backing) };
    // EBUSY is trylock's ordinary answer, not a failure.
    if rc != 0 && rc != 16 {
        report_mutex_failure(name, ptr, m, rc);
    }
    rc
}

#[cfg(target_arch = "aarch64")]
mutex_op!(mutex_lock, pthread_mutex_lock);
#[cfg(target_arch = "aarch64")]
mutex_op!(mutex_trylock, pthread_mutex_trylock);
#[cfg(target_arch = "aarch64")]
mutex_op!(mutex_unlock, pthread_mutex_unlock);

#[cfg(target_arch = "aarch64")]
pub extern "C" fn mutex_timedlock(mutex: *mut c_void, abstime: *const c_void) -> c_int {
    // SAFETY: bionic's contract is a pointer to a 40-byte pthread_mutex_t.
    let Some(backing) = (unsafe { overlay_ref::<BionicMutex>(mutex) }).and_then(mutex_backing) else {
        return libc_einval();
    };
    // SAFETY: `backing` is the live glibc mutex behind the caller's; `struct
    // timespec` is identical between the two libcs, the same assumption
    // `cond_timedwait` already makes above.
    unsafe { pthread_mutex_timedlock(backing, abstime) }
}

// -------------------------------------------------------------- thread attrs
//
// aarch64 only: 56 bytes in bionic against 64 in glibc. There is no static
// initialiser, so this reuses [`resolve`]/[`destroy_backing`].
// `pthread_getattr_np` describes an *existing* thread, so it has its own path.
//
// `pthread_create` must translate `attr` too, through
// `cordial_pthread_attr_real` below, or a non-default attr (a set stack size)
// hands glibc a 56-byte object it reads as 64.

/// An overlay on all 56 bytes of bionic's `pthread_attr_t`.
#[cfg(target_arch = "aarch64")]
#[repr(C)]
struct BionicAttr {
    state: AtomicU32,
    real_lo: AtomicU32,
    real_hi: AtomicU32,
    _reserved: [u32; 11],
}

#[cfg(target_arch = "aarch64")]
wrapper!(BionicAttr, pthread_attr_destroy);

/// Both pthread_attr_init and pthread_getattr_np take uninitialised output.
/// A reused stack slot can still say READY but no longer hold a valid pointer.
/// Initialise the bytes before borrowing them, without destroying old contents.
///
/// # Safety
/// A non-null pointer must give exclusive access to a writable, aligned
/// bionic pthread_attr_t for the duration of the borrow.
#[cfg(target_arch = "aarch64")]
unsafe fn fresh_attr<'a>(attr: *mut c_void) -> Option<&'a BionicAttr> {
    if attr.is_null() {
        return None;
    }
    let slot = attr.cast::<BionicAttr>();
    // SAFETY: the caller provides the full slot. All-zero is a valid
    // BionicAttr with state UNINIT and no backing object.
    unsafe {
        slot.write_bytes(0, 1);
        Some(&*slot)
    }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_init(attr: *mut c_void) -> c_int {
    // SAFETY: bionic supplies a writable 56-byte pthread_attr_t output.
    let Some(a) = (unsafe { fresh_attr(attr) }) else {
        return libc_einval();
    };
    status_of(resolve(a, |p| {
        // SAFETY: the new backing block fits glibc's pthread_attr_t.
        unsafe { pthread_attr_init(p) };
    }))
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_destroy(attr: *mut c_void) -> c_int {
    // SAFETY: as above.
    let Some(a) = (unsafe { overlay_ref::<BionicAttr>(attr) }) else {
        return libc_einval();
    };
    destroy_backing(a);
    0
}

/// Resolve an attr's backing object, auto-initialising if a setter or getter is
/// reached with no `pthread_attr_init`, as `cond` and `sem` do.
#[cfg(target_arch = "aarch64")]
fn attr_backing(a: &BionicAttr) -> Option<*mut c_void> {
    let backing = resolve(a, |p| {
        // SAFETY: `p` is a fresh BACKING_SIZE block, far larger than glibc's
        // `pthread_attr_t`.
        unsafe { pthread_attr_init(p) };
    });
    (!backing.is_null()).then_some(backing)
}

/// Run `op` on the real glibc attr behind a bionic one, or EINVAL for a null
/// or corrupt one. Every setter and getter below is this plus one glibc call.
///
/// # Safety
///
/// `attr`, if non-null, must be a live 56-byte `pthread_attr_t`; and `op` must
/// pass the backing object it is handed only to glibc functions that take a
/// `pthread_attr_t`.
#[cfg(target_arch = "aarch64")]
unsafe fn with_attr(attr: *const c_void, op: impl FnOnce(*mut c_void) -> c_int) -> c_int {
    // SAFETY: the caller's obligation, stated above.
    match unsafe { overlay_ref::<BionicAttr>(attr) }.and_then(attr_backing) {
        Some(backing) => op(backing),
        None => libc_einval(),
    }
}

/// bionic's `PTHREAD_STACK_MIN` on LP64, four pages.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
const BIONIC_STACK_MIN: usize = 16 * 1024;

/// The stack size to hand glibc for one bionic was asked for, or `None` where
/// bionic would refuse it too.
///
/// glibc on aarch64 refuses anything under 128 KiB. The engine's FMOD answers
/// `FMOD_ERR_INTERNAL` (28) when refused, and by its default sizes asks for
/// 96 KiB for its file thread, so a refusal is raised to the host's minimum
/// instead. `pthread_attr_getstacksize` then reports the raised size. INFERRED:
/// not seen in a running game that this is what failed the sounds in #117.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
fn host_stack_size(requested: usize, host_min: usize) -> Option<usize> {
    (requested >= BIONIC_STACK_MIN).then(|| requested.max(host_min))
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_setstacksize(attr: *mut c_void, stacksize: usize) -> c_int {
    let Some(stacksize) = host_stack_size(stacksize, libc::PTHREAD_STACK_MIN) else {
        return libc_einval();
    };
    // SAFETY: bionic's contract is a 56-byte pthread_attr_t, and the closure
    // hands the backing object to a glibc attr function.
    unsafe { with_attr(attr, |b| pthread_attr_setstacksize(b, stacksize)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_getstacksize(attr: *const c_void, out: *mut usize) -> c_int {
    // SAFETY: as above; `out` is the caller's, written by glibc.
    unsafe { with_attr(attr, |b| pthread_attr_getstacksize(b, out)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_setdetachstate(attr: *mut c_void, state: c_int) -> c_int {
    // SAFETY: as above.
    unsafe { with_attr(attr, |b| pthread_attr_setdetachstate(b, state)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_getdetachstate(attr: *const c_void, out: *mut c_int) -> c_int {
    // SAFETY: as above.
    unsafe { with_attr(attr, |b| pthread_attr_getdetachstate(b, out)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_setguardsize(attr: *mut c_void, guardsize: usize) -> c_int {
    // SAFETY: as above.
    unsafe { with_attr(attr, |b| pthread_attr_setguardsize(b, guardsize)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_getguardsize(attr: *const c_void, out: *mut usize) -> c_int {
    // SAFETY: as above.
    unsafe { with_attr(attr, |b| pthread_attr_getguardsize(b, out)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_setschedparam(attr: *mut c_void, param: *const c_void) -> c_int {
    // SAFETY: as above; `struct sched_param` is `{ int sched_priority; }` in
    // both libcs. INFERRED: checked against bionic's header, not measured
    // against glibc.
    unsafe { with_attr(attr, |b| pthread_attr_setschedparam(b, param)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_getschedparam(attr: *const c_void, param: *mut c_void) -> c_int {
    // SAFETY: as above.
    unsafe { with_attr(attr, |b| pthread_attr_getschedparam(b, param)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_setstack(attr: *mut c_void, stackaddr: *mut c_void, stacksize: usize) -> c_int {
    // SAFETY: as above.
    unsafe { with_attr(attr, |b| pthread_attr_setstack(b, stackaddr, stacksize)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn attr_getstack(attr: *const c_void, stackaddr: *mut *mut c_void, stacksize: *mut usize) -> c_int {
    // SAFETY: as above.
    unsafe { with_attr(attr, |b| pthread_attr_getstack(b, stackaddr, stacksize)) }
}

#[cfg(target_arch = "aarch64")]
pub extern "C" fn getattr_np(thread: c_ulong, attr: *mut c_void) -> c_int {
    // SAFETY: bionic supplies a writable 56-byte pthread_attr_t output.
    let Some(a) = (unsafe { fresh_attr(attr) }) else {
        return libc_einval();
    };
    getattr_np_on(a, thread)
}

#[cfg(target_arch = "aarch64")]
fn getattr_np_on(a: &BionicAttr, thread: c_ulong) -> c_int {
    let mut result: c_int = 0;
    let backing = resolve(a, |p| {
        // SAFETY: `p` is a fresh BACKING_SIZE block, far larger than glibc's
        // `pthread_attr_t`; `thread` is a handle the caller obtained.
        result = unsafe { pthread_getattr_np(thread, p) };
    });
    if backing.is_null() {
        libc_einval()
    } else {
        result
    }
}

/// The glibc backing object for a `pthread_attr_t*` handed to `pthread_create`,
/// for `native/thread_trace.cpp`. A null `attr`, the common case, or one that
/// cannot be resolved is returned unchanged.
#[cfg(target_arch = "aarch64")]
#[unsafe(no_mangle)]
pub extern "C" fn cordial_pthread_attr_real(attr: *const c_void) -> *const c_void {
    // SAFETY: as `attr_backing` above: null, or a live 56-byte attr.
    match unsafe { overlay_ref::<BionicAttr>(attr) }.and_then(attr_backing) {
        Some(backing) => backing,
        None => attr,
    }
}

// ------------------------------------------------- once, and thread-local keys

// glibc's. Renamed so the forwarding wrappers below can carry bionic's names.
unsafe extern "C" {
    #[link_name = "pthread_once"]
    fn host_pthread_once(control: *mut c_int, init_routine: Option<extern "C" fn()>) -> c_int;
    #[link_name = "pthread_key_create"]
    fn host_pthread_key_create(key: *mut c_uint, destructor: Option<extern "C" fn(*mut c_void)>) -> c_int;
    #[link_name = "pthread_key_delete"]
    fn host_pthread_key_delete(key: c_uint) -> c_int;
    #[link_name = "pthread_getspecific"]
    fn host_pthread_getspecific(key: c_uint) -> *mut c_void;
    #[link_name = "pthread_setspecific"]
    fn host_pthread_setspecific(key: c_uint, value: *const c_void) -> c_int;
}

/// `pthread_once`, forwarded to the host's.
///
/// This and the key functions cannot be stubs: a stub's 0 means success, so the
/// initialiser is taken to have run or `pthread_getspecific` returns a NULL that
/// is dereferenced. bionic's own `pthread_key.cpp` cannot be used either, since
/// it reads thread-specific data off a thread bionic created, and every thread
/// here is the host's.
///
/// Forwarding is safe only because `pthread_once_t` (an `int`, initialiser 0) and
/// `pthread_key_t` are laid out identically in both libcs, which is no general
/// licence (`struct stat`, `sigset_t`, `sem_t`).
///
/// **INFERRED**: bionic sets the top bit of its keys and glibc's start at 0, so
/// code treating key 0 as "no key" would be wrong here.
///
/// # Safety
///
/// `control` must point at the 4 bytes of bionic's `pthread_once_t`, statically or
/// `PTHREAD_ONCE_INIT` initialised and never passed to bionic's implementation.
pub unsafe extern "C" fn once(control: *mut c_int, init_routine: Option<extern "C" fn()>) -> c_int {
    // SAFETY: `control` is null or points at 4 bytes in both libcs, and nothing
    // here ever makes a `&mut` to it: threads race on a once-control by design,
    // so the borrow is of the atomic it is, not of a plain `int`.
    let Some(control) = (unsafe { overlay_ref::<AtomicI32>(control as *const c_void) }) else {
        return libc_einval();
    };
    once_on(control, init_routine)
}

fn once_on(control: &AtomicI32, init_routine: Option<extern "C" fn()>) -> c_int {
    // SAFETY: a bionic once-control that has never been passed to bionic's
    // implementation holds a state glibc's understands, and `AtomicI32` has the
    // layout of the `int` it borrows. `init_routine` is a plain `void (*)(void)`.
    unsafe { host_pthread_once(control.as_ptr(), init_routine) }
}

/// `pthread_key_create`. bionic's `pthread_key_t` is signed, glibc's is not,
/// hence the local rather than a cast of the caller's pointer — and nothing is
/// written back unless the host says it succeeded, which is bionic's contract.
///
/// # Safety
///
/// `key` must point at 4 bytes of writable storage for the caller's
/// `pthread_key_t`.
pub unsafe extern "C" fn key_create(key: *mut c_int, destructor: Option<extern "C" fn(*mut c_void)>) -> c_int {
    if key.is_null() {
        return libc_einval();
    }
    match new_key(destructor) {
        Ok(created) => {
            // SAFETY: non-null per the check above; the caller's
            // `pthread_key_t*`, 4 bytes in both libcs.
            unsafe { store_out(key, created) };
            0
        }
        Err(rc) => rc,
    }
}

/// The host's `pthread_key_create`, with the key converted to bionic's signed
/// type and an error status returned as the `Err`, so that nothing is ever
/// written for the caller to mistake for a key.
fn new_key(destructor: Option<extern "C" fn(*mut c_void)>) -> Result<c_int, c_int> {
    let mut host_key: c_uint = 0;
    // SAFETY: `host_key` is a live 4-byte slot; the destructor is passed through
    // untouched and glibc calls it on the same thread bionic would have.
    let rc = unsafe { host_pthread_key_create(&mut host_key, destructor) };
    if rc == 0 {
        Ok(host_key as c_int)
    } else {
        Err(rc)
    }
}

pub extern "C" fn key_delete(key: c_int) -> c_int {
    // SAFETY: a key is an opaque scalar; an invalid one is rejected by glibc.
    unsafe { host_pthread_key_delete(key as c_uint) }
}

pub extern "C" fn getspecific(key: c_int) -> *mut c_void {
    // SAFETY: as above. A key never created returns null, as bionic's does.
    unsafe { host_pthread_getspecific(key as c_uint) }
}

/// # Safety
///
/// `value` is stored and handed back by [`getspecific`], never dereferenced
/// here, so this has no requirement on it beyond being a value the caller
/// intends to get back; `key` is an opaque scalar glibc rejects if invalid.
pub unsafe extern "C" fn setspecific(key: c_int, value: *const c_void) -> c_int {
    // SAFETY: as above. `value` is stored, never dereferenced.
    unsafe { host_pthread_setspecific(key as c_uint, value) }
}

fn libc_einval() -> c_int {
    22 // EINVAL, identical in both libcs
}

/// `CORDIAL_COND_PASSTHROUGH=1`: leave `pthread_cond_*` to the host on x86_64.
///
/// **A diagnostic switch, off by default, not a fix.** The wrapper is not needed
/// there, and this makes "is it behind the startup freeze" a same-binary A/B.
/// `sem_*` stays wrapped. Only meaningful with `--host-libc`; without it the
/// symbols fall to stubs.
fn cond_passthrough() -> bool {
    cfg!(target_arch = "x86_64") && std::env::var_os("CORDIAL_COND_PASSTHROUGH").is_some_and(|v| v == "1")
}

/// Everything this module replaces.
pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    overrides_with(cond_passthrough())
}

fn overrides_with(bypass_cond: bool) -> Vec<(&'static str, *mut c_void)> {
    macro_rules! f {
        ($name:literal, $fn:expr) => {
            ($name, $fn as *const () as *mut c_void)
        };
    }
    let mut v = vec![
        f!("pthread_cond_init", cond_init),
        f!("pthread_cond_destroy", cond_destroy),
        f!("pthread_cond_wait", cond_wait),
        f!("pthread_cond_timedwait", cond_timedwait),
        f!("pthread_cond_signal", cond_signal),
        f!("pthread_cond_broadcast", cond_broadcast),
        f!("sem_init", semaphore_init),
        f!("sem_destroy", semaphore_destroy),
        f!("sem_post", semaphore_post),
        f!("sem_wait", semaphore_wait),
        f!("sem_trywait", semaphore_trywait),
        // Forwarded, not wrapped. These are here so `--lib-dir` alone does not
        // need `--host-libc` for them; see `once` for why forwarding is right
        // for these five and wrong for the two above.
        f!("pthread_once", once),
        f!("pthread_key_create", key_create),
        f!("pthread_key_delete", key_delete),
        f!("pthread_getspecific", getspecific),
        f!("pthread_setspecific", setspecific),
    ];
    // `pthread_mutex_t` and `pthread_attr_t` need translating only on aarch64.
    #[cfg(target_arch = "aarch64")]
    v.extend([
        f!("pthread_mutex_init", mutex_init),
        f!("pthread_mutex_destroy", mutex_destroy),
        f!("pthread_mutex_lock", mutex_lock),
        f!("pthread_mutex_trylock", mutex_trylock),
        f!("pthread_mutex_unlock", mutex_unlock),
        f!("pthread_mutex_timedlock", mutex_timedlock),
        f!("pthread_attr_init", attr_init),
        f!("pthread_attr_destroy", attr_destroy),
        f!("pthread_attr_setstacksize", attr_setstacksize),
        f!("pthread_attr_getstacksize", attr_getstacksize),
        f!("pthread_attr_setdetachstate", attr_setdetachstate),
        f!("pthread_attr_getdetachstate", attr_getdetachstate),
        f!("pthread_attr_setguardsize", attr_setguardsize),
        f!("pthread_attr_getguardsize", attr_getguardsize),
        f!("pthread_attr_setschedparam", attr_setschedparam),
        f!("pthread_attr_getschedparam", attr_getschedparam),
        f!("pthread_attr_setstack", attr_setstack),
        f!("pthread_attr_getstack", attr_getstack),
        f!("pthread_getattr_np", getattr_np),
    ]);
    if bypass_cond {
        v.retain(|(name, _)| !name.starts_with("pthread_cond_"));
    }
    v
}

#[cfg(test)]
mod tests;
