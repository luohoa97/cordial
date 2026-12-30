use super::*;

#[test]
fn wrappers_fit_inside_the_bionic_objects() {
    // A wrapper is an overlay on storage the caller allocated to bionic's
    // size, so it must never be larger than bionic's type. `sem_t` is 16
    // and the overlay uses all of it; `pthread_cond_t` is 48 and the
    // overlay spans all 48, of which it reads and writes the first 12.
    assert!(std::mem::size_of::<BionicCond>() <= 48);
    assert_eq!(std::mem::size_of::<BionicSem>(), 16);
    #[cfg(target_arch = "aarch64")]
    {
        assert_eq!(std::mem::size_of::<BionicMutex>(), 40);
        assert_eq!(std::mem::size_of::<BionicAttr>(), 56);
    }
}

/// A timed wait must release and retake the mutex the caller actually holds
/// (see [`wait_mutex`]) and leave the wrapper usable.
#[test]
fn cond_timedwait_keeps_the_mutex_usable() {
    let mut cond_storage = [0u64; 6];
    let mut mutex_storage = [0u64; 5];
    let cond = cond_storage.as_mut_ptr() as *mut c_void;
    let mutex = mutex_storage.as_mut_ptr() as *mut c_void;
    let lock = mutex_lock_for_test(mutex);
    assert_eq!(lock, 0);
    // An absolute CLOCK_REALTIME deadline already in the past: the wait
    // releases the mutex, times out at once and retakes it.
    let ts = [0i64, 0i64];
    let rc = unsafe { cond_timedwait(cond, mutex, ts.as_ptr() as *const c_void) };
    assert_eq!(rc, 110, "ETIMEDOUT");
    assert_eq!(mutex_unlock_for_test(mutex), 0);
    #[cfg(target_arch = "aarch64")]
    assert_eq!(mutex_storage[0] as u32, READY);
}

fn mutex_lock_for_test(m: *mut c_void) -> c_int {
    #[cfg(target_arch = "aarch64")]
    {
        mutex_lock(m)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        unsafe extern "C" {
            fn pthread_mutex_lock(mutex: *mut c_void) -> c_int;
        }
        unsafe { pthread_mutex_lock(m) }
    }
}

fn mutex_unlock_for_test(m: *mut c_void) -> c_int {
    #[cfg(target_arch = "aarch64")]
    {
        mutex_unlock(m)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        unsafe extern "C" {
            fn pthread_mutex_unlock(mutex: *mut c_void) -> c_int;
        }
        unsafe { pthread_mutex_unlock(m) }
    }
}

#[test]
fn cond_passthrough_drops_exactly_the_cond_overrides() {
    let names = |bypass| -> Vec<&'static str> { overrides_with(bypass).into_iter().map(|(n, _)| n).collect() };
    let wrapped = names(false);
    let bypassed = names(true);
    assert!(wrapped.contains(&"pthread_cond_wait"));
    assert!(wrapped.contains(&"pthread_cond_broadcast"));
    assert!(!bypassed.iter().any(|n| n.starts_with("pthread_cond_")));
    // Everything else, sem_* above all, is untouched by the switch.
    assert!(bypassed.contains(&"sem_wait"));
    assert!(bypassed.contains(&"pthread_once"));
    let kept: Vec<_> = wrapped.iter().filter(|n| !n.starts_with("pthread_cond_")).collect();
    assert_eq!(kept.len(), bypassed.len());
}

#[test]
fn statically_initialised_cond_works() {
    // bionic's PTHREAD_COND_INITIALIZER is all zeroes; signalling one that
    // was never explicitly initialised must still work.
    // u64 storage is more aligned than the bionic object requires. The
    // wrapper itself uses only four-byte atomics because bionic condition
    // variables are allowed to start at four-byte alignment. Six words, not
    // four: the overlay is 48 bytes, and a reference to it over 32 bytes of
    // storage is undefined behaviour even though only 12 are touched.
    let mut storage = [0u64; 6];
    let cond = storage.as_mut_ptr() as *mut c_void;
    // SAFETY: `cond` is six zeroed words, a valid static-initialised cond.
    unsafe {
        assert_eq!(cond_signal(cond), 0);
        assert_eq!(cond_broadcast(cond), 0);
        assert_eq!(cond_destroy(cond), 0);
    }
}

/// Hammers the first use of a statically-initialised condition variable, where
/// lazy initialisation races and a lost wakeup would look like a wait nothing
/// ends. The signal follows the unlock, leaving the most room for that.
///
/// x86_64 only: it locks with the host's `pthread_mutex_t`.
#[cfg(target_arch = "x86_64")]
#[test]
fn first_use_race_never_loses_a_wakeup() {
    use std::sync::atomic::AtomicU32;
    use std::sync::mpsc;
    use std::time::Duration;

    unsafe extern "C" {
        fn pthread_mutex_lock(m: *mut c_void) -> c_int;
        fn pthread_mutex_unlock(m: *mut c_void) -> c_int;
    }
    #[repr(C, align(16))]
    struct Fresh {
        cond: [u64; 6],
        mutex: [u64; 5],
        flag: AtomicU32,
    }

    const WORKERS: usize = 4;
    const ROUNDS: usize = 3000;
    let (tx, rx) = mpsc::channel::<usize>();
    for w in 0..WORKERS {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for round in 0..ROUNDS {
                let fresh = Box::into_raw(Box::new(Fresh { cond: [0; 6], mutex: [0; 5], flag: AtomicU32::new(0) }));
                let addr = fresh as usize;
                let waiter = std::thread::spawn(move || {
                    let f = addr as *mut Fresh;
                    // SAFETY: `f` outlives both threads; the join below orders the free.
                    unsafe {
                        let m = std::ptr::addr_of_mut!((*f).mutex) as *mut c_void;
                        let c = std::ptr::addr_of_mut!((*f).cond) as *mut c_void;
                        pthread_mutex_lock(m);
                        while (*f).flag.load(Ordering::Acquire) == 0 {
                            cond_wait(c, m);
                        }
                        pthread_mutex_unlock(m);
                    }
                });
                // Vary who gets there first, including simultaneously.
                for _ in 0..(round % 7) * 40 {
                    std::hint::spin_loop();
                }
                // SAFETY: as above.
                unsafe {
                    let m = std::ptr::addr_of_mut!((*fresh).mutex) as *mut c_void;
                    let c = std::ptr::addr_of_mut!((*fresh).cond) as *mut c_void;
                    pthread_mutex_lock(m);
                    (*fresh).flag.store(1, Ordering::Release);
                    pthread_mutex_unlock(m);
                    if round % 2 == 0 {
                        cond_signal(c);
                    } else {
                        cond_broadcast(c);
                    }
                }
                waiter.join().unwrap();
                // SAFETY: both users are done.
                unsafe {
                    cond_destroy(std::ptr::addr_of_mut!((*fresh).cond) as *mut c_void);
                    drop(Box::from_raw(fresh));
                }
            }
            tx.send(w).unwrap();
        });
    }
    drop(tx);
    for _ in 0..WORKERS {
        rx.recv_timeout(Duration::from_secs(60))
            .expect("a worker never finished: a wakeup was lost on a cond's first use");
    }
}

#[test]
fn init_destroy_roundtrip_does_not_leak_state() {
    let mut storage = [0u64; 6];
    let cond = storage.as_mut_ptr() as *mut c_void;
    // SAFETY: `cond` is a live, correctly-sized `pthread_cond_t` on this
    // thread's stack, per `cond_init`/`cond_destroy`'s own contracts.
    unsafe {
        assert_eq!(cond_init(cond, std::ptr::null()), 0);
        assert_eq!(cond_destroy(cond), 0);
        // Destroyed wrappers return to the zero state, so they can be reused.
        assert_eq!(cond_init(cond, std::ptr::null()), 0);
        assert_eq!(cond_destroy(cond), 0);
    }
}

#[test]
fn once_runs_the_initialiser_exactly_once() {
    static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    extern "C" fn init() {
        RUNS.fetch_add(1, Ordering::SeqCst);
    }
    // bionic's PTHREAD_ONCE_INIT is 0, and so is glibc's. A control that
    // was only ever statically initialised is valid for both.
    let mut control: c_int = 0;
    // SAFETY: `control` is a live, statically-zeroed `pthread_once_t` on
    // this thread's stack, per `once`'s own contract.
    unsafe {
        assert_eq!(once(&mut control, Some(init)), 0);
        assert_eq!(once(&mut control, Some(init)), 0);
    }
    assert_eq!(RUNS.load(Ordering::SeqCst), 1);

    // The control, not the routine, is what remembers. A second control
    // runs it again — otherwise the count above proves nothing.
    let mut second: c_int = 0;
    // SAFETY: as above.
    unsafe {
        assert_eq!(once(&mut second, Some(init)), 0);
    }
    assert_eq!(RUNS.load(Ordering::SeqCst), 2);
}

#[test]
fn thread_specific_data_round_trips() {
    let mut key: c_int = -1;
    // SAFETY: `key` is a live 4-byte slot on this thread's stack, per
    // `key_create`/`setspecific`'s own contracts.
    unsafe {
        assert_eq!(key_create(&mut key, None), 0);
    }
    // A key with nothing stored reads as null, which is what the caller
    // that used to get a stubbed 0 was entitled to expect.
    assert!(getspecific(key).is_null());
    let value = 0xC0FFEEusize as *const c_void;
    // SAFETY: as above.
    unsafe {
        assert_eq!(setspecific(key, value), 0);
    }
    assert_eq!(getspecific(key), value as *mut c_void);
    assert_eq!(key_delete(key), 0);
}

#[test]
fn thread_specific_data_is_per_thread() {
    // The property bionic's own implementation would have got wrong here:
    // it reads the slot table hanging off the thread pointer, which for a
    // host-created thread is glibc's.
    let mut key: c_int = -1;
    // SAFETY: as `thread_specific_data_round_trips` above.
    unsafe {
        assert_eq!(key_create(&mut key, None), 0);
        assert_eq!(setspecific(key, std::ptr::dangling()), 0);
    }

    let elsewhere = key;
    let seen = std::thread::spawn(move || getspecific(elsewhere) as usize).join().unwrap();
    assert_eq!(seen, 0, "a fresh thread must not see this thread's value");
    assert_eq!(getspecific(key) as usize, 1);
    assert_eq!(key_delete(key), 0);
}

#[test]
fn null_arguments_are_refused_rather_than_dereferenced() {
    // SAFETY: both refuse a null argument before doing anything with it,
    // which is exactly what this test asserts.
    unsafe {
        assert_eq!(once(std::ptr::null_mut(), None), libc_einval());
        assert_eq!(key_create(std::ptr::null_mut(), None), libc_einval());
    }
}

#[test]
fn semaphore_counts() {
    let mut storage = [0u64; 2];
    let sem = storage.as_mut_ptr() as *mut c_void;
    // SAFETY: `sem` is a live 16-byte bionic `sem_t` on this stack.
    unsafe {
        assert_eq!(semaphore_init(sem, 0, 1), 0);
        assert_eq!(semaphore_wait(sem), 0); // consumes the one permit
        assert_ne!(semaphore_trywait(sem), 0); // none left
        assert_eq!(semaphore_post(sem), 0);
        assert_eq!(semaphore_trywait(sem), 0);
        assert_eq!(semaphore_destroy(sem), 0);
    }
}

// ------------------------------------------------- the safe inner functions
//
// These cover the lazy-init protocol itself, without the pointer cast.

fn fresh_cond() -> BionicCond {
    BionicCond {
        state: AtomicU32::new(0),
        real_lo: AtomicU32::new(0),
        real_hi: AtomicU32::new(0),
        _reserved: [0; 9],
    }
}

fn fresh_sem() -> BionicSem {
    BionicSem { state: AtomicU32::new(0), real_lo: AtomicU32::new(0), real_hi: AtomicU32::new(0), _reserved: 0 }
}

fn backing_address(real_lo: &AtomicU32, real_hi: &AtomicU32) -> u64 {
    real_lo.load(Ordering::SeqCst) as u64 | ((real_hi.load(Ordering::SeqCst) as u64) << 32)
}

#[test]
fn first_use_creates_the_backing_object_and_destroy_returns_the_wrapper_to_zero() {
    let c = fresh_cond();
    assert_eq!(on_cond(&c, pthread_cond_signal), 0);
    assert_eq!(c.state.load(Ordering::SeqCst), READY);
    assert_ne!(backing_address(&c.real_lo, &c.real_hi), 0);

    destroy_backing(&c);
    assert_eq!(c.state.load(Ordering::SeqCst), UNINIT);
    assert_eq!(backing_address(&c.real_lo, &c.real_hi), 0);

    // The wrapper is reusable, which is what a bionic condition variable
    // that is destroyed and then used again by sloppy code relies on.
    assert_eq!(on_cond(&c, pthread_cond_broadcast), 0);
    destroy_backing(&c);
    // And destroying the already destroyed is nothing, not a double free.
    destroy_backing(&c);
    assert_eq!(c.state.load(Ordering::SeqCst), UNINIT);
}

#[test]
fn a_wrapper_in_a_state_this_file_never_wrote_is_refused_not_adopted() {
    let c = fresh_cond();
    c.state.store(0xDEAD_BEEF, Ordering::SeqCst);
    assert!(cond_backing(&c).is_none());
    assert_eq!(on_cond(&c, pthread_cond_signal), libc_einval());
    // Refusing must not have scribbled on it: a caller that hands over
    // garbage should see the same garbage when it looks again.
    assert_eq!(c.state.load(Ordering::SeqCst), 0xDEAD_BEEF);
    // An explicit init is the documented way back, and replaces it.
    assert_eq!(cond_init_on(&c, std::ptr::null()), 0);
    assert_eq!(c.state.load(Ordering::SeqCst), READY);
    destroy_backing(&c);
}

#[test]
fn threads_racing_on_a_fresh_wrapper_agree_on_one_backing_object() {
    // Eight threads reach the same all-zero condition variable at once.
    // Exactly one may allocate; the rest must see its address, never their
    // own, or a signal would go to an object nobody waits on.
    let c = std::sync::Arc::new(fresh_cond());
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let (c, barrier) = (c.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                cond_backing(&c).expect("a fresh wrapper resolves") as usize
            })
        })
        .collect();
    let addresses: Vec<usize> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(addresses.windows(2).all(|w| w[0] == w[1]), "{addresses:x?}");
    destroy_backing(&*c);
}

#[test]
fn a_semaphore_wrapper_counts_through_the_inner_functions() {
    let s = fresh_sem();
    assert_eq!(semaphore_init_on(&s, 0, 2), 0);
    assert_eq!(on_sem(&s, sem_wait), 0);
    assert_eq!(on_sem(&s, sem_wait), 0);
    assert_ne!(on_sem(&s, sem_trywait), 0, "two permits, two waits, none left");
    destroy_backing(&s);

    // A semaphore that skipped `sem_init` is created with a zero count
    // rather than crashing: one post makes exactly one permit.
    let skipped = fresh_sem();
    assert_eq!(on_sem(&skipped, sem_post), 0);
    assert_eq!(on_sem(&skipped, sem_trywait), 0);
    assert_ne!(on_sem(&skipped, sem_trywait), 0);
    destroy_backing(&skipped);
}

#[test]
fn re_initialising_a_wrapper_replaces_its_backing_object() {
    let s = fresh_sem();
    assert_eq!(semaphore_init_on(&s, 0, 0), 0);
    assert_ne!(on_sem(&s, sem_trywait), 0);
    // A second init with a count must be a new semaphore, not the old one.
    assert_eq!(semaphore_init_on(&s, 0, 1), 0);
    assert_eq!(on_sem(&s, sem_trywait), 0);
    destroy_backing(&s);
}

#[test]
fn every_entry_point_refuses_a_null_object_with_einval() {
    let null = std::ptr::null_mut::<c_void>();
    let einval = libc_einval();
    let mut storage = [0u64; 6];
    let live = storage.as_mut_ptr() as *mut c_void;
    // SAFETY: each refuses a null first argument before touching it; the
    // timed wait's other pointers are never read on that path.
    unsafe {
        assert_eq!(cond_init(null, std::ptr::null()), einval);
        assert_eq!(cond_wait(null, live), einval);
        assert_eq!(cond_timedwait(null, live, std::ptr::null()), einval);
        assert_eq!(cond_destroy(null), einval);
        assert_eq!(cond_signal(null), einval);
        assert_eq!(cond_broadcast(null), einval);
        assert_eq!(semaphore_init(null, 0, 0), einval);
        assert_eq!(semaphore_destroy(null), einval);
        assert_eq!(semaphore_post(null), einval);
        assert_eq!(semaphore_wait(null), einval);
        assert_eq!(semaphore_trywait(null), einval);
    }

    // A good condition variable with no mutex to release is refused too,
    // and does so before it blocks.
    // SAFETY: `live` is six zeroed words, a valid static-initialised cond.
    unsafe {
        assert_eq!(cond_wait(live, null), einval);
        assert_eq!(cond_timedwait(live, null, std::ptr::null()), einval);
    }
    // SAFETY: as above.
    unsafe { assert_eq!(cond_destroy(live), 0) };
}

#[test]
fn a_once_control_is_borrowed_as_the_atomic_it_is() {
    static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    extern "C" fn init() {
        RUNS.fetch_add(1, Ordering::SeqCst);
    }
    let control = AtomicI32::new(0);
    assert_eq!(once_on(&control, Some(init)), 0);
    assert_eq!(once_on(&control, Some(init)), 0);
    assert_eq!(RUNS.load(Ordering::SeqCst), 1);
    assert_ne!(control.load(Ordering::SeqCst), 0, "glibc recorded completion in the control");
}

#[test]
fn a_created_key_is_returned_as_the_value_not_through_a_pointer() {
    let key = new_key(None).expect("the host has keys to spare");
    assert!(getspecific(key).is_null());
    assert_eq!(key_delete(key), 0);
    // Deleting the same key twice is the host's EINVAL, passed through.
    assert_ne!(key_delete(key), 0);
}

#[test]
fn static_mutex_words_map_to_the_kind_they_were_declared_with() {
    assert_eq!(static_mutex_kind(0), Some(StaticMutexKind::Normal));
    assert_eq!(static_mutex_kind(1 << 14), Some(StaticMutexKind::Recursive));
    assert_eq!(static_mutex_kind(2 << 14), Some(StaticMutexKind::ErrorCheck));
    // Our own markers and anything hand-written are not static patterns.
    for raw in [READY, INITIALISING, 3 << 14, 0x1234, u32::MAX] {
        assert_eq!(static_mutex_kind(raw), None, "{raw:#x}");
    }
}

/// Only behaviour shows that glibc agrees with `glibc_type`'s numbers.
#[test]
fn the_glibc_mutex_types_behave_as_their_names_say() {
    unsafe extern "C" {
        fn pthread_mutexattr_init(attr: *mut c_void) -> c_int;
        fn pthread_mutexattr_destroy(attr: *mut c_void) -> c_int;
        fn pthread_mutexattr_settype(attr: *mut c_void, kind: c_int) -> c_int;
        fn pthread_mutex_init(m: *mut c_void, attr: *const c_void) -> c_int;
        fn pthread_mutex_destroy(m: *mut c_void) -> c_int;
        fn pthread_mutex_lock(m: *mut c_void) -> c_int;
        fn pthread_mutex_trylock(m: *mut c_void) -> c_int;
        fn pthread_mutex_unlock(m: *mut c_void) -> c_int;
    }
    assert_eq!(StaticMutexKind::Normal.glibc_type(), None);
    for (kind, relock) in [(StaticMutexKind::Recursive, 0), (StaticMutexKind::ErrorCheck, 35)] {
        let glibc_kind = kind.glibc_type().expect("not the default");
        let (mut attr, mut mutex) = ([0u64; 16], [0u64; 16]);
        let (a, m) = (attr.as_mut_ptr() as *mut c_void, mutex.as_mut_ptr() as *mut c_void);
        // SAFETY: both are 128 zeroed, 8-aligned bytes, far larger than
        // glibc's attribute and mutex objects, used on this thread only.
        unsafe {
            assert_eq!(pthread_mutexattr_init(a), 0);
            assert_eq!(pthread_mutexattr_settype(a, glibc_kind), 0);
            assert_eq!(pthread_mutex_init(m, a), 0);
            assert_eq!(pthread_mutexattr_destroy(a), 0);
            assert_eq!(pthread_mutex_lock(m), 0);
            // `relock` is what a second lock by the owner answers: success
            // for recursive, EDEADLK (35) for error-checking.
            let rc = pthread_mutex_trylock(m);
            if relock == 0 {
                assert_eq!(rc, 0, "{kind:?}");
                assert_eq!(pthread_mutex_unlock(m), 0);
            } else {
                assert_eq!(rc, 16, "{kind:?}: trylock on a held error-checking mutex is EBUSY");
                assert_eq!(pthread_mutex_lock(m), relock, "{kind:?}");
            }
            assert_eq!(pthread_mutex_unlock(m), 0);
            assert_eq!(pthread_mutex_destroy(m), 0);
        }
    }
}

#[test]
fn mutex_words_are_reported_eight_hex_digits_each() {
    // The three words glibc left in a bionic mutex it should never have seen
    // (see `wait_mutex`).
    assert_eq!(format_words(&[2, 0xfc00_1e00, 0x0002_0754]), "0x00000002 0xfc001e00 0x00020754");
    assert_eq!(format_words(&[]), "");
}

// ---------------------------------------------------- aarch64-only: mutexes

#[cfg(target_arch = "aarch64")]
#[test]
fn statically_initialised_normal_mutex_locks_and_unlocks() {
    // bionic's PTHREAD_MUTEX_INITIALIZER is all zeroes; locking one that
    // was never explicitly initialised must still work, and must behave
    // as a normal (non-recursive) mutex.
    let mut storage = [0u64; 5]; // 40 bytes
    let m = storage.as_mut_ptr() as *mut c_void;
    assert_eq!(mutex_lock(m), 0);
    assert_eq!(mutex_unlock(m), 0);
    assert_eq!(mutex_destroy(m), 0);
}

#[cfg(target_arch = "aarch64")]
#[test]
fn statically_initialised_recursive_mutex_can_be_relocked_by_its_owner() {
    // PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP's raw value, `1 << 14`.
    const RECURSIVE_INITIALIZER: u64 = 1 << 14;
    let mut storage = [0u64; 5];
    storage[0] = RECURSIVE_INITIALIZER;
    let m = storage.as_mut_ptr() as *mut c_void;
    assert_eq!(mutex_lock(m), 0);
    assert_eq!(mutex_trylock(m), 0, "a recursive mutex must let its own owner lock it again");
    assert_eq!(mutex_unlock(m), 0);
    assert_eq!(mutex_unlock(m), 0);
    assert_eq!(mutex_destroy(m), 0);
}

#[cfg(target_arch = "aarch64")]
#[test]
fn statically_initialised_errorcheck_mutex_refuses_a_self_relock() {
    // PTHREAD_ERRORCHECK_MUTEX_INITIALIZER_NP, `2 << 14`.
    const ERRORCHECK_INITIALIZER: u64 = 2 << 14;
    let mut storage = [0u64; 5];
    storage[0] = ERRORCHECK_INITIALIZER;
    let m = storage.as_mut_ptr() as *mut c_void;
    assert_eq!(mutex_lock(m), 0);
    assert_ne!(mutex_lock(m), 0, "an errorcheck mutex must refuse a self-relock rather than deadlock or succeed");
    assert_eq!(mutex_unlock(m), 0);
    assert_eq!(mutex_destroy(m), 0);
}

#[cfg(target_arch = "aarch64")]
#[test]
fn mutex_lock_is_exclusive_under_contention() {
    // If the lock were not truly exclusive -- the whole point of the
    // wrapper existing -- concurrent threads racing on this
    // load-then-store would lose increments and the final count would
    // come out short.
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    const THREADS: usize = 8;
    const ITERS: usize = 2000;

    let mut storage = [0u64; 5];
    let m = storage.as_mut_ptr() as *mut c_void;
    assert_eq!(mutex_init(m, std::ptr::null()), 0);
    let address = m as usize;

    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            std::thread::spawn(move || {
                let mutex = address as *mut c_void;
                for _ in 0..ITERS {
                    assert_eq!(mutex_lock(mutex), 0);
                    let v = COUNTER.load(Ordering::Relaxed);
                    COUNTER.store(v + 1, Ordering::Relaxed);
                    assert_eq!(mutex_unlock(mutex), 0);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(COUNTER.load(Ordering::SeqCst), (THREADS * ITERS) as u32);
    assert_eq!(mutex_destroy(m), 0);
}

#[cfg(target_arch = "aarch64")]
fn fresh_mutex(state: u32) -> BionicMutex {
    BionicMutex {
        state: AtomicU32::new(state),
        real_lo: AtomicU32::new(0),
        real_hi: AtomicU32::new(0),
        _reserved: [0; 7],
    }
}

#[cfg(target_arch = "aarch64")]
#[test]
fn the_mutex_inner_function_refuses_a_null_or_corrupt_mutex() {
    let einval = libc_einval();
    let null = std::ptr::null_mut::<c_void>();
    assert_eq!(on_mutex(None, null, "pthread_mutex_lock", pthread_mutex_lock), einval);

    let corrupt = fresh_mutex(0x1234);
    assert_eq!(on_mutex(Some(&corrupt), null, "pthread_mutex_lock", pthread_mutex_lock), einval);
    assert_eq!(corrupt.state.load(Ordering::SeqCst), 0x1234, "refused, not adopted");
}

#[cfg(target_arch = "aarch64")]
#[test]
fn a_static_recursive_pattern_resolves_to_a_recursive_backing_mutex() {
    let m = fresh_mutex(1 << 14);
    let null = std::ptr::null_mut::<c_void>();
    assert_eq!(on_mutex(Some(&m), null, "pthread_mutex_lock", pthread_mutex_lock), 0);
    assert_eq!(m.state.load(Ordering::SeqCst), READY);
    assert_eq!(on_mutex(Some(&m), null, "pthread_mutex_trylock", pthread_mutex_trylock), 0);
    assert_eq!(on_mutex(Some(&m), null, "pthread_mutex_unlock", pthread_mutex_unlock), 0);
    assert_eq!(on_mutex(Some(&m), null, "pthread_mutex_unlock", pthread_mutex_unlock), 0);
    destroy_backing(&m);
    assert_eq!(m.state.load(Ordering::SeqCst), UNINIT);
}

// ------------------------------------------------------- aarch64-only: attrs

#[cfg(target_arch = "aarch64")]
#[test]
fn attr_outputs_ignore_stale_ready_marker_and_pointer() {
    // Model a stack slot with the marker left over and the pointer overwritten.
    let mut storage = [u64::MAX; 7];
    storage[0] = u64::from(READY);
    let attr = storage.as_mut_ptr().cast();
    assert_eq!(attr_init(attr), 0);
    assert_eq!(attr_destroy(attr), 0);

    storage.fill(u64::MAX);
    storage[0] = u64::from(READY);
    // SAFETY: pthread_self returns the calling thread's live handle.
    let me = unsafe { libc::pthread_self() };
    assert_eq!(getattr_np(me, storage.as_mut_ptr().cast()), 0);
    assert_eq!(attr_destroy(storage.as_mut_ptr().cast()), 0);
}

#[cfg(target_arch = "aarch64")]
#[test]
fn attr_setstacksize_round_trips_through_the_getter() {
    let mut storage = [0u64; 7]; // 56 bytes
    let attr = storage.as_mut_ptr() as *mut c_void;
    assert_eq!(attr_init(attr), 0);
    let requested: usize = 1 << 20;
    assert_eq!(attr_setstacksize(attr, requested), 0);
    let mut got: usize = 0;
    assert_eq!(attr_getstacksize(attr, &mut got), 0);
    assert_eq!(got, requested);
    assert_eq!(attr_destroy(attr), 0);
}

#[cfg(target_arch = "aarch64")]
#[test]
fn attr_round_trips_a_set_stack_size_through_pthread_create() {
    // The path the engine takes: `attr_init`/`setstacksize`, then
    // `cordial_pthread_create`, then the new thread reading its stack size
    // back through `getattr_np`.
    unsafe extern "C" {
        fn cordial_pthread_create(
            thread: *mut c_ulong,
            attr: *const c_void,
            start_routine: extern "C" fn(*mut c_void) -> *mut c_void,
            arg: *mut c_void,
        ) -> c_int;
        fn pthread_join(thread: c_ulong, retval: *mut *mut c_void) -> c_int;
        fn pthread_self() -> c_ulong;
    }

    static SEEN_STACK: AtomicU32 = AtomicU32::new(0);
    // A whole page above PTHREAD_STACK_MIN on any Linux, and page-aligned
    // so nothing rounds it before the read-back.
    const REQUESTED_STACK: usize = 1 << 20;

    extern "C" fn start(_: *mut c_void) -> *mut c_void {
        let mut self_attr_storage = [0u64; 7];
        let self_attr = self_attr_storage.as_mut_ptr() as *mut c_void;
        // SAFETY: `pthread_self` takes no arguments and returns the
        // calling thread's own handle.
        let me = unsafe { pthread_self() };
        assert_eq!(getattr_np(me, self_attr), 0);
        let mut size: usize = 0;
        assert_eq!(attr_getstacksize(self_attr, &mut size), 0);
        SEEN_STACK.store(size as u32, Ordering::SeqCst);
        assert_eq!(attr_destroy(self_attr), 0);
        std::ptr::null_mut()
    }

    let mut attr_storage = [0u64; 7];
    let attr = attr_storage.as_mut_ptr() as *mut c_void;
    assert_eq!(attr_init(attr), 0);
    assert_eq!(attr_setstacksize(attr, REQUESTED_STACK), 0);

    let mut thread: c_ulong = 0;
    // SAFETY: `attr` is a live, initialised BionicAttr; `start` matches
    // the expected signature and returns null.
    let rc = unsafe { cordial_pthread_create(&mut thread, attr, start, std::ptr::null_mut()) };
    assert_eq!(rc, 0, "pthread_create with a translated attr must succeed");
    // SAFETY: `thread` came from the `cordial_pthread_create` call above.
    assert_eq!(unsafe { pthread_join(thread, std::ptr::null_mut()) }, 0);

    // At least, not exactly: glibc may round a stack up (a 1 MiB request has
    // come back as 2 MiB). The default is 8 MiB or more, so the bound above
    // still catches the size being dropped.
    let seen = SEEN_STACK.load(Ordering::SeqCst) as usize;
    assert!(
        seen >= REQUESTED_STACK && seen <= 4 * REQUESTED_STACK,
        "the new thread must see at least the stack size that was set on \
         the attr it was created with, round-tripped through \
         pthread_create and pthread_getattr_np (saw {seen})"
    );
    assert_eq!(attr_destroy(attr), 0);
}

#[test]
fn a_stack_bionic_accepts_is_raised_to_the_hosts_minimum() {
    let host_min = 128 * 1024;
    assert_eq!(host_stack_size(96 * 1024, host_min), Some(host_min));
    assert_eq!(host_stack_size(1 << 20, host_min), Some(1 << 20));
    assert_eq!(host_stack_size(BIONIC_STACK_MIN - 1, host_min), None);
}

#[cfg(target_arch = "aarch64")]
#[test]
fn a_stack_under_glibcs_minimum_still_starts_a_thread() {
    unsafe extern "C" {
        fn cordial_pthread_create(
            thread: *mut c_ulong,
            attr: *const c_void,
            start_routine: extern "C" fn(*mut c_void) -> *mut c_void,
            arg: *mut c_void,
        ) -> c_int;
        fn pthread_join(thread: c_ulong, retval: *mut *mut c_void) -> c_int;
    }
    extern "C" fn start(_: *mut c_void) -> *mut c_void {
        std::ptr::null_mut()
    }

    let mut storage = [0u64; 7];
    let attr = storage.as_mut_ptr() as *mut c_void;
    assert_eq!(attr_init(attr), 0);
    // FMOD's file thread: 64 KiB and its 32 KiB margin.
    assert_eq!(attr_setstacksize(attr, 96 * 1024), 0);
    let mut thread: c_ulong = 0;
    // SAFETY: `attr` is a live, initialised BionicAttr and `start` returns null.
    assert_eq!(unsafe { cordial_pthread_create(&mut thread, attr, start, std::ptr::null_mut()) }, 0);
    // SAFETY: `thread` came from the call above.
    assert_eq!(unsafe { pthread_join(thread, std::ptr::null_mut()) }, 0);
    assert_eq!(attr_destroy(attr), 0);
}

#[cfg(target_arch = "aarch64")]
#[test]
fn a_null_attr_is_refused_and_left_alone_by_pthread_create() {
    let null = std::ptr::null_mut::<c_void>();
    assert_eq!(attr_init(null), libc_einval());
    assert_eq!(attr_destroy(null), libc_einval());
    assert_eq!(attr_setstacksize(null, 1 << 20), libc_einval());
    assert_eq!(getattr_np(0, null), libc_einval());
    // `pthread_create` passes null for "default attributes", and the
    // translation must hand that back as it is.
    assert!(cordial_pthread_attr_real(std::ptr::null()).is_null());
}
