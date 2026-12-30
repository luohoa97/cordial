//! The launcher's end of `cordial.runtime/1` (ADR-055).
//!
//! It lives in `cordial-protocol-launcher` so `cordial-session` (ADR-070), which
//! has no GTK, can be the launcher side of the protocol too. Re-exported here
//! so every `cordial_shell::runtime_session::` path keeps working.

pub use cordial_protocol_launcher::*;
