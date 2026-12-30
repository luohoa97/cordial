//! Who is polling, with what timeout, and what `epoll_wait` hands back. A global
//! count cannot tell the engine's own zero-timeout loop from a descriptor of
//! ours that stays ready and is never drained.
//!
//! Each slot has one writer, so counters are plain loads and stores: a locked
//! increment at ten million calls a second would measure the instrument.

use std::sync::atomic::{AtomicU64, Ordering};

/// Room for every thread seen polling; `OVERFLOW` counts calls that found
/// no slot.
const SLOTS: usize = 24;

#[repr(align(64))]
pub struct Slot {
    /// 0 means free. Claimed once, by CAS, by the thread it belongs to.
    pub tid: AtomicU64,
    pub calls: AtomicU64,
    /// Requested timeout, bucketed: negative (block), zero (do not wait),
    /// 1..=9 ms, 10 ms and over.
    pub t_block: AtomicU64,
    pub t_zero: AtomicU64,
    pub t_short: AtomicU64,
    pub t_long: AtomicU64,
    /// `epoll_wait` reported nothing ready.
    pub r_empty: AtomicU64,
    pub r_wake: AtomicU64,
    pub r_callback: AtomicU64,
    pub r_ident: AtomicU64,
    /// A ready descriptor that no registration claims. It is level triggered and
    /// nothing reads it, so this is what would prove a spin is ours.
    pub r_unclaimed: AtomicU64,
    pub last_unclaimed_fd: AtomicU64,
    /// Nanoseconds inside `epoll_wait`, sampled every 1024th call so the clock
    /// reads do not dominate.
    pub ns: AtomicU64,
    pub ns_samples: AtomicU64,
    /// What the last report saw, so the pump can print a rate.
    pub prev_calls: AtomicU64,
}

impl Slot {
    const fn new() -> Slot {
        const fn z() -> AtomicU64 {
            AtomicU64::new(0)
        }
        Slot {
            tid: z(),
            calls: z(),
            t_block: z(),
            t_zero: z(),
            t_short: z(),
            t_long: z(),
            r_empty: z(),
            r_wake: z(),
            r_callback: z(),
            r_ident: z(),
            r_unclaimed: z(),
            last_unclaimed_fd: z(),
            ns: z(),
            ns_samples: z(),
            prev_calls: z(),
        }
    }
}

pub static SLOTS_TABLE: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];
pub static OVERFLOW: AtomicU64 = AtomicU64::new(0);

/// One writer per counter, so a separate load and store is enough.
#[inline(always)]
pub fn bump(c: &AtomicU64) {
    c.store(c.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
}

thread_local! {
    /// `usize::MAX` until this thread has looked for a slot.
    static MINE: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

/// This thread's slot, claiming one on first use. `None` once the table is
/// full, which `OVERFLOW` then records.
pub fn slot() -> Option<&'static Slot> {
    let idx = MINE.with(|m| {
        let cached = m.get();
        if cached != usize::MAX {
            return cached;
        }
        let tid = crate::ffi_util::gettid() as u64;
        for (i, s) in SLOTS_TABLE.iter().enumerate() {
            if s.tid.compare_exchange(0, tid, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                m.set(i);
                return i;
            }
        }
        m.set(SLOTS);
        SLOTS
    });
    SLOTS_TABLE.get(idx)
}

/// Whether to account at all. Read once; when off, `pollOnce` pays a
/// relaxed load and nothing else.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_INSTR").is_some())
}

/// One line per polling thread, rates since the previous call.
pub fn report(dt: f64) -> String {
    let mut out = String::new();
    for s in SLOTS_TABLE.iter() {
        let tid = s.tid.load(Ordering::Relaxed);
        let calls = s.calls.load(Ordering::Relaxed);
        if tid == 0 || calls == 0 {
            continue;
        }
        let prev = s.prev_calls.swap(calls, Ordering::Relaxed);
        let rate = (calls - prev) as f64 / dt;
        let samples = s.ns_samples.load(Ordering::Relaxed).max(1);
        let name = std::fs::read_to_string(format!("/proc/self/task/{tid}/comm")).unwrap_or_default();
        out.push_str(&format!(
            "poll tid={tid} ({}) {rate:.0}/s timeout[block={} zero={} 1-9={} 10+={}] \
             ret[empty={} wake={} cb={} ident={} unclaimed={} lastfd={}] epoll_wait~{}ns\n",
            name.trim(),
            s.t_block.load(Ordering::Relaxed),
            s.t_zero.load(Ordering::Relaxed),
            s.t_short.load(Ordering::Relaxed),
            s.t_long.load(Ordering::Relaxed),
            s.r_empty.load(Ordering::Relaxed),
            s.r_wake.load(Ordering::Relaxed),
            s.r_callback.load(Ordering::Relaxed),
            s.r_ident.load(Ordering::Relaxed),
            s.r_unclaimed.load(Ordering::Relaxed),
            s.last_unclaimed_fd.load(Ordering::Relaxed) as i64,
            s.ns.load(Ordering::Relaxed) / samples,
        ));
    }
    let over = OVERFLOW.load(Ordering::Relaxed);
    if over != 0 {
        out.push_str(&format!("poll census table full; {over} calls unattributed\n"));
    }
    out
}
