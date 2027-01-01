//! Whether WebKitGTK can start the sandbox it runs pages in.
//!
//! Where it cannot, opening a web view ends the whole process: WebKitGTK treats a
//! failed bubblewrap as fatal. Ubuntu 24.04 refuses the user namespace bubblewrap
//! needs to every program without an AppArmor profile (ADR-032). So this is asked
//! before one is opened. Turning the sandbox off instead would run Roblox's pages
//! with the user's own access to their files.

use std::path::Path;
use std::process::{Command, Stdio};

/// Set by the AppImage's `AppRun` when it could not put WebKitGTK's helpers in
/// place, which is fatal to a web view too.
const NO_HELPERS: &str = "CORDIAL_NO_WEB_HELPERS";

/// Whether a web view would end this process. Runs bubblewrap once, which takes
/// milliseconds. False where that cannot be told.
pub fn refused() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some();
    if set(NO_HELPERS) {
        return true;
    }
    // Where WebKitGTK does not use bubblewrap itself, by its own rules
    // (`shouldUseBubblewrap`).
    let does_without = Path::new("/.flatpak-info").exists()
        || Path::new("/run/.containerenv").exists()
        || ["SNAP", "SNAP_NAME", "SNAP_REVISION"].into_iter().all(set)
        || std::env::var("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS").is_ok_and(|v| v != "0");
    !does_without && fails(Path::new("/usr/bin/bwrap"))
}

/// Whether `bwrap` runs and fails. One that is not there is not a failure: the path
/// is fixed when WebKitGTK is built, and is another on NixOS.
fn fails(bwrap: &Path) -> bool {
    Command::new(bwrap)
        // What WebKitGTK asks when it wants to know the same inside a container.
        .args(["--ro-bind", "/", "/", "--proc", "/proc", "--dev", "/dev", "--unshare-all", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| !status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bubblewrap_that_runs_and_fails_counts() {
        let _spawning = crate::spawning();
        assert!(fails(Path::new("/bin/false")));
        assert!(!fails(Path::new("/bin/true")));
        assert!(!fails(Path::new("/nonexistent/bwrap")));
    }
}
