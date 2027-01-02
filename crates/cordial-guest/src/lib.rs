//! Runs arm64 guest code inside an x86-64 Cordial, through dynarmic.
//!
//! The Quest build's `libroblox.so` is arm64: its instructions are translated in
//! process while everything it imports stays native
//! (`docs/vr/dynarmic-design.md`). Only the mechanism lives here (Jits, the stub
//! page, calls both ways, the guest's `mmap` family, the thunks that cannot be
//! generic); nothing knows about Roblox.
//!
//! ADR-001's line is kept by construction (design §7): a handler attaches only
//! to a slot of Cordial's own stub page, and only an SVC from that slot reaches
//! it, never one at an engine address (`Runtime::install`,
//! `tests/stub_page.rs`). Nothing here writes the engine's code.
//!
//! The crate is empty off x86-64, since dynarmic has no arm64 host backend, and
//! without the `dynarmic` feature (on through `cordial-runtime/vr`), since
//! dynarmic needs Boost's headers and a plain `cargo build` should not.

// An ABI edge ADR-036 names: guest registers are raw bit patterns and the Jit is
// a C++ object behind a C shim.
#![allow(unsafe_code)]

#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
mod abi;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
mod clock;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub mod code;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
mod entry;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
mod ffi;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
mod jit;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
mod keys;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
mod mem;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
mod stop;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
mod string;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub mod thunks;

#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub use abi::{collect, invoke, printf_types, write_ret, Ret, Ty, VaList};
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub use entry::{host_entry, host_entry_count, ArgMap};
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub use ffi::HostRet;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub use keys::{key_clean_all, KEYS};
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub use string::STRING_FUNCTIONS;

/// Guest instructions the translator has fetched to translate, process-wide
/// (a block translated twice counts twice).
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub fn translated_instructions() -> u64 {
    // SAFETY: reads an atomic counter.
    unsafe { ffi::cg_translated_instructions() }
}

/// `strtold`, returning the guest's binary128 `long double` as two words.
/// See `cg_strtold_quad` in `native/shim.cpp` for what is and is not exact.
///
/// # Safety
///
/// `s` must be a C string and `end` null or writable.
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub unsafe fn strtold_quad(s: *const std::ffi::c_char, end: *mut *mut std::ffi::c_char, out: &mut [u64; 2]) {
    // SAFETY: the caller's guarantee.
    unsafe { ffi::cg_strtold_quad(s, end, out) }
}
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub use jit::{
    guest_call, guest_call_args, guest_stack_of, guest_threads, last_fault_context, set_thread_stack, set_trace,
    thread_depth, thread_guest_stack, thread_jit_count, Call, Exception, Fault, FaultContext, Handler, MonitorMode,
    Options, Returned, Runtime, StackSpec, Stats, ThreadInfo, UNSAFE_FP_INACCURATE_NAN, UNSAFE_FP_REDUCED_ERROR,
    UNSAFE_FP_UNFUSE_FMA,
};
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub use mem::Mapping;
#[cfg(all(feature = "dynarmic", target_arch = "x86_64"))]
pub use stop::{set_library, stopped};
