//! The arm64 guest's half of the runtime: what the Quest build's engine imports,
//! answered natively while `cordial-guest` translates its code (ADR-053). Behind
//! the `vr` feature (Cargo.toml says why it is off by default) and x86-64 only, as
//! the translator is. [`dex`] is plain Rust and keeps its tests on aarch64.

#[cfg(target_arch = "x86_64")]
pub mod audio;
pub mod dex;
#[cfg(target_arch = "x86_64")]
pub mod frame_time;
#[cfg(target_arch = "x86_64")]
pub mod jni;
#[cfg(target_arch = "x86_64")]
pub mod libc;
#[cfg(target_arch = "x86_64")]
pub mod link;
#[cfg(target_arch = "x86_64")]
pub mod ovr;
#[cfg(target_arch = "x86_64")]
pub mod sys;
#[cfg(target_arch = "x86_64")]
pub mod vk;
#[cfg(target_arch = "x86_64")]
pub mod xr;
