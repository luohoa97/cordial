//! `cordial-session`: the program between the launcher and one runtime for the
//! length of one game (ADR-070).
//!
//! It is the launcher's side of `cordial.runtime/1` for a runtime that is not
//! the launcher's child, and the owner of everything ADR-055 gave "the
//! launcher" for a game's duration: the plugin host, so a plugin's presence and
//! grants outlive the launcher window; and the capture of the runtime's own
//! stdout and stderr. It has no window and no GTK, which is why it can run
//! beside `cordial-rosemary` without the AOSP linker or the shell.
//!
//! **What reaches plugins is only what the runtime says.** A runtime publishes
//! `engine.version`, `game.joined`, `game.presence` and so on over the
//! protocol; this crate maps those onto the core events plugins subscribe to
//! (ADR-026). A runtime that publishes nothing, which `cordial-rosemary` does
//! today, therefore gives plugins `client.launch` and `client.shutdown` and
//! nothing between, and says so in [`Summary`] rather than letting a plugin
//! wait for a presence that cannot come.

mod env;
mod events;
mod relay;
mod supervise;

pub use env::SessionEnv;
pub use events::{core_event_for, Tracker};
pub use supervise::{run, Config, Summary};
