//! `cordial-session`: the program between the launcher and one runtime for one
//! game (ADR-070). It takes the launcher's side of `cordial.runtime/1`, runs the
//! plugin host, so presence and grants outlive the launcher window, and captures
//! the runtime's output. No window and no GTK.
//!
//! Plugins see only what the runtime says (ADR-026). `cordial-rosemary` publishes
//! nothing today, so they get `client.launch` and `client.shutdown` only, and
//! [`Summary`] says so.

mod env;
mod events;
mod relay;
mod supervise;

pub use env::SessionEnv;
pub use events::{core_event_for, Tracker};
pub use supervise::{run, Config, Summary};
