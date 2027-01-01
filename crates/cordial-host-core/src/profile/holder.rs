//! Which process holds a profile, what it is doing, and asking it to stop.

use std::ffi::c_int;
use std::path::Path;

unsafe extern "C" {
    fn kill(pid: c_int, sig: c_int) -> c_int;
}

/// `SIGTERM`, `SIGKILL`, and `ESRCH` for the process having already gone. All
/// three are stable across every Linux ABI Cordial runs on.
const SIGTERM: c_int = 15;

const SIGKILL: c_int = 9;

const ESRCH: c_int = 3;

/// The process holding a profile's lock, so a refusal can name something to act
/// on: there is often no window to find.
#[derive(Debug, Clone)]
pub struct Holder {
    pub pid: u32,
    /// `/proc/<pid>/cmdline`, NULs replaced with spaces. Empty if unreadable.
    pub command: String,
    /// How long it has been up, from its start time.
    pub running_for: Option<std::time::Duration>,
    /// `ROSEMARY_PREFIX`, read while the process was alive: once it has exited
    /// its environment is gone, but its siblings on the same prefix may not be.
    pub prefix: Option<String>,
}

impl Holder {
    /// The program's file name, for a log line. Not the whole command line,
    /// which can carry a join link.
    pub fn name(&self) -> Option<&str> {
        self.command.split_whitespace().next()?.rsplit('/').next()
    }

    /// Whether this is one of ours, and so may be offered closing. Deliberately
    /// narrow: a button that ends whatever has the file open will one day end
    /// something else.
    pub fn is_cordial(&self) -> bool {
        self.command.contains("cordial-run")
            || self.command.contains("cordial-rosemary")
            || self.command.contains("cordial-session")
            || self.rosemary_prefix().is_some_and(|p| p.contains("/cordial/profiles/"))
    }

    /// The `ROSEMARY_PREFIX` this process was started with. Cordial sets it
    /// under its own profile directory, which is how `rosemary server`, whose
    /// command line says nothing about Cordial, is still recognised as ours.
    fn rosemary_prefix(&self) -> Option<String> {
        if self.prefix.is_some() {
            return self.prefix.clone();
        }
        let raw = std::fs::read(format!("/proc/{}/environ", self.pid)).ok()?;
        raw.split(|b| *b == 0)
            .find_map(|e| e.strip_prefix(b"ROSEMARY_PREFIX="))
            .map(|v| String::from_utf8_lossy(v).into_owned())
    }

    /// This holder and, if it has a Rosemary prefix, every process started with
    /// the same one: ending only the holder left the rest running.
    fn family(&self) -> Vec<u32> {
        let mut pids = vec![self.pid];
        if let Some(prefix) = self.rosemary_prefix() {
            let want = format!("ROSEMARY_PREFIX={prefix}");
            if let Ok(dir) = std::fs::read_dir("/proc") {
                for e in dir.flatten() {
                    let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
                    let hit = std::fs::read(e.path().join("environ"))
                        .map(|raw| raw.split(|b| *b == 0).any(|x| x == want.as_bytes()))
                        .unwrap_or(false);
                    if hit && !pids.contains(&pid) {
                        pids.push(pid);
                    }
                }
            }
        }
        pids
    }

    /// The game behind a holder that is only its wrapper (`cordial-session`,
    /// `cordial-rosemary`). Neither has `ROSEMARY_PREFIX` itself, so forcing one
    /// closed left the game running and the profile busy.
    fn wrapped_game(&self) -> Vec<u32> {
        let Some((_, rest)) = self.command.split_once("--profile-dir ") else { return Vec::new() };
        let dir = rest.split(" --").next().unwrap_or(rest);
        rosemary_processes(&Path::new(dir).join("rosemary").join("prefix"))
    }

    /// Whether any process of the family, or a wrapped game, is still running.
    pub fn family_running(&self) -> bool {
        self.family().into_iter().chain(self.wrapped_game()).any(|pid| Path::new(&format!("/proc/{pid}")).exists())
    }

    /// Roughly how long it has been up, for a sentence rather than a log line.
    pub fn running_for_text(&self) -> Option<String> {
        let secs = self.running_for?.as_secs();
        Some(match secs {
            0..=90 => format!("{secs} seconds"),
            91..=5400 => format!("{} minutes", (secs + 30) / 60),
            _ => format!("{} hours", (secs + 1800) / 3600),
        })
    }

    /// Whether this process and its family are gone. Asked of `/proc` rather
    /// than by re-taking the lock: the lock frees when the descriptor closes,
    /// before the process has finished exiting, and a relaunch then would write
    /// the profile alongside it.
    pub fn has_exited(&self) -> bool {
        !Path::new(&format!("/proc/{}", self.pid)).exists() && !self.family_running()
    }

    /// Ask this holder and its family to stop. `SIGTERM`, so the engine can
    /// finish writing the storage in the profile.
    ///
    /// Refuses a holder that fails [`Self::is_cordial`], although callers check
    /// first: a check next to the `kill` is one a refactor cannot move away from
    /// it.
    pub fn ask_to_stop(&self) -> Result<(), String> {
        if !self.is_cordial() {
            return Err(format!(
                "process {} is not a Cordial client, so Cordial will not close it: {}",
                self.pid, self.command
            ));
        }
        for pid in self.family() {
            // SAFETY: `kill` with a signal number is safe for any pid; the worst
            // case is ESRCH, which is the process having exited already.
            if unsafe { kill(pid as c_int, SIGTERM) } != 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() != Some(ESRCH) {
                    return Err(format!("could not close process {pid}: {e}"));
                }
            }
        }
        Ok(())
    }

    /// `SIGKILL` the holder, its family and a wrapped game. Only after [`Self::ask_to_stop`] has
    /// had its chance (`window/profile_busy.rs` escalates): the engine gets none to finish
    /// writing `rbx-storage.db` or a cookie. Guarded like `ask_to_stop`.
    pub fn force_stop(&self) -> Result<(), String> {
        if !self.is_cordial() {
            return Err(format!(
                "process {} is not a Cordial client, so Cordial will not close it: {}",
                self.pid, self.command
            ));
        }
        for pid in self.family().into_iter().chain(self.wrapped_game()) {
            // SAFETY: as in `ask_to_stop`.
            if unsafe { kill(pid as c_int, SIGKILL) } != 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() != Some(ESRCH) {
                    return Err(format!("could not force-close process {pid}: {e}"));
                }
            }
        }
        Ok(())
    }

    /// Total CPU time of this process in kernel jiffies (`utime` plus `stime` from
    /// `/proc/<pid>/stat`). Two samples tell a busy process from a blocked one
    /// without a debugger.
    ///
    /// `comm`, the second field, is parenthesised and may itself contain spaces or
    /// parentheses, so split at the *last* `)` (`proc(5)`).
    pub fn cpu_ticks(&self) -> Option<u64> {
        let raw = std::fs::read_to_string(format!("/proc/{}/stat", self.pid)).ok()?;
        let after_comm = raw.rsplit_once(')')?.1;
        let fields: Vec<&str> = after_comm.split_whitespace().collect();
        // The slice starts at `state`, field 3 in proc(5), so utime (field 14)
        // and stime (15) are at 11 and 12.
        let utime: u64 = fields.get(11)?.parse().ok()?;
        let stime: u64 = fields.get(12)?.parse().ok()?;
        Some(utime + stime)
    }

    /// The kernel function the main thread is blocked in, from
    /// `/proc/<pid>/wchan`. A runnable thread reads empty or `"0"` and some
    /// kernels refuse the read, so `None` means "could not tell", never "not
    /// blocked".
    pub fn wchan(&self) -> Option<String> {
        let raw = std::fs::read_to_string(format!("/proc/{}/wchan", self.pid)).ok()?;
        let raw = raw.trim();
        if raw.is_empty() || raw == "0" {
            return None;
        }
        Some(raw.to_string())
    }
}

/// How long `pid` has been running. Not the mtime of `/proc/<pid>`, which is
/// when the entry was first looked up.
fn running_for(pid: u32) -> Option<std::time::Duration> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `starttime`, field 22 of proc(5), in ticks since boot. The slice starts at
    // field 3, as in `cpu_ticks`. A tick is 1/100 s in this interface on both
    // architectures Cordial builds for.
    let started: u64 = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    let uptime: f64 = uptime.split_whitespace().next()?.parse().ok()?;
    let seconds = uptime - started as f64 / 100.0;
    Some(std::time::Duration::from_secs_f64(seconds.max(0.0)))
}

/// Which process has `path` open, if it can be told. Not from `/proc/locks`,
/// which names whoever took the lock: after [`super::Claim::hand_to`] that is a
/// launcher that has usually exited. The lock follows the open file, so
/// `/proc/*/fd` is scanned for it.
///
/// Best effort: processes of other users or mount namespaces are not matched, so
/// `None` means "could not tell", never "nobody holds it".
pub(super) fn holder_of(path: &Path) -> Option<Holder> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        // `acquire` still has the lock file open when it calls this, so without
        // the skip it could name itself as the holder.
        if pid == std::process::id() {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
            continue; // Another user's process, or one that exited mid-scan.
        };
        for fd in fds.flatten() {
            if std::fs::read_link(fd.path()).ok().as_deref() != Some(target.as_path()) {
                continue;
            }
            let command = std::fs::read(entry.path().join("cmdline"))
                .map(|raw| String::from_utf8_lossy(&raw).replace('\0', " ").trim().to_string())
                .unwrap_or_default();
            let running_for = running_for(pid);
            let mut holder = Holder { pid, command, running_for, prefix: None };
            holder.prefix = holder.rosemary_prefix();
            return Some(holder);
        }
    }
    None
}

/// Processes of this user whose environment names `prefix` as their Rosemary
/// prefix and which are running Rosemary: the client and the `rosemary server`
/// that outlives it. Both tests are needed, or a browser started by `xdg-open`
/// from the game, which inherits the variable, would be killed too. Through
/// `/proc`, since `cordial-rosemary` may not hold the unsafe code a subreaper
/// needs (ADR-036).
pub fn rosemary_processes(prefix: &Path) -> Vec<u32> {
    let want = format!("ROSEMARY_PREFIX={}", prefix.display());
    let me = std::process::id();
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
        .filter(|pid| *pid != me)
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .map(|raw| raw.split(|b| *b == 0).any(|entry| entry == want.as_bytes()))
                .unwrap_or(false)
        })
        .filter(|pid| runs_rosemary(*pid))
        .collect()
}

/// Whether `pid` has a program called `rosemary` mapped. Not `/proc/<pid>/exe`,
/// which is the dynamic loader when the AppImage uses its own glibc. The second
/// name is what the Nix package's wrapper runs.
fn runs_rosemary(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/maps")).is_ok_and(|maps| {
        String::from_utf8_lossy(&maps).lines().any(|line| {
            let line = line.trim_end_matches(" (deleted)");
            line.ends_with("/rosemary") || line.ends_with("/.rosemary-wrapped")
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// `/proc/<pid>` is first looked up here, well after the start.
    #[test]
    fn the_age_is_the_process_s_and_not_the_proc_entry_s() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let age = running_for(child.id()).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(age >= Duration::from_secs(1) && age < Duration::from_secs(20), "{age:?}");
    }

    #[test]
    fn the_name_leaves_out_the_path_and_the_arguments() {
        let command = "/usr/bin/cordial-run --join-url roblox://x/y".to_string();
        let holder = Holder { pid: 1, command, running_for: None, prefix: None };
        assert_eq!(holder.name(), Some("cordial-run"));
        assert_eq!(Holder { command: String::new(), ..holder }.name(), None);
    }
}
