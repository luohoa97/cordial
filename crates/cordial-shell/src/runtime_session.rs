//! The launcher's end of `cordial.runtime/1` (ADR-055).
//!
//! It lives in `cordial-runtime-link` so `cordial-session` (ADR-069), which
//! has no GTK, can be the launcher side of the protocol too. Re-exported here
//! so every `cordial_shell::runtime_session::` path keeps working.

pub use cordial_runtime_link::*;
