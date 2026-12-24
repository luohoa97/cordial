//! Profiles, and the claim an instance takes on one.
//!
//! [ADR-012](../../../docs/adr/ADR-012-profiles-and-instances.md): an
//! *instance* is a running process and a *profile* is the directory holding
//! one account's Roblox storage. A profile is held by at most one instance at
//! a time. Two processes writing one `appData` and one cookie store corrupt
//! them, and it presents as a Cordial bug, so the lock is not left to
//! convention.
//!
//! **This is the only implementation of that lock**, used by both the launcher
//! and the client. Do not write a second copy: the one `cordial-runtime` used
//! to have was never called, and `cordial-run` ran unlocked.
//!
//! Which door a process uses depends on who started it. A launcher calls
//! [`acquire`] then [`Claim::hand_to`], so the *instance* holds the claim. A
//! client calls [`claim_for_instance`], which adopts the handed-down
//! descriptor if there is one and takes its own lock if not. A client that
//! re-locked unconditionally would refuse itself.

use std::ffi::c_int;
use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};

extern "C" {
    fn flock(fd: c_int, operation: c_int) -> c_int;
    // Declared variadic because it is. Wrapping a variadic function in a
    // fixed-arity declaration is what makes `CORDIAL_TRACE=1` abort the engine,
    // and the lesson is cheap enough to apply to a two-line `fcntl` call.
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
}

/// `SIGTERM`, `SIGKILL`, and `ESRCH` for the process having already gone. All
/// three are stable across every Linux ABI Cordial runs on.
const SIGTERM: c_int = 15;
const SIGKILL: c_int = 9;
const ESRCH: c_int = 3;

/// `LOCK_EX | LOCK_NB` from `sys/file.h`. Non-blocking on purpose: a second
/// launch should say so immediately rather than hang waiting for the first to
/// exit, which reads as the client failing to start.
const LOCK_EX_NB: c_int = 2 | 4;

/// `F_SETFD` from `fcntl.h`, and the empty flag set that clears `FD_CLOEXEC`.
const F_SETFD: c_int = 2;

/// `FD_CLOEXEC`, put *back* on the descriptor once the client that was handed
/// it has adopted it — see [`claim_for_instance`]. Clearing it is how the lock
/// crosses one `exec`; leaving it clear is how the lock would keep crossing
/// every subsequent one, and the client execs `bwrap` and `deno` for plugin
/// sandboxes (`cordial_plugins::sandbox`). A sandbox outliving the client
/// would hold the profile with no window and no engine attached to it.
const FD_CLOEXEC: c_int = 1;

/// The descriptor number [`Claim::hand_to`] passed down, named in the child's
/// environment.
///
/// A client cannot tell an inherited lock from no lock by looking at its own
/// descriptor table — fd 3 is fd 3 either way — and the difference decides
/// whether it must take a lock or must not. So the shell says which, at exactly
/// the point it hands the descriptor over, and [`claim_for_instance`] checks
/// the answer against `/proc/self/fd` rather than believing it.
pub const HANDED_LOCK: &str = "CORDIAL_PROFILE_LOCK_FD";

/// Where profiles live. `$XDG_DATA_HOME/cordial/profiles`, falling back the way
/// the rest of the tree does.
pub fn root() -> PathBuf {
    std::env::var_os("CORDIAL_PROFILE_ROOT").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(std::env::temp_dir)
            .join("cordial/profiles")
    })
}

/// A profile name that cannot escape the profile root.
///
/// Names reach this from a settings entry the user types into, so `../` and
/// absolute paths are refused rather than sanitised — quietly rewriting a name
/// would mean the profile someone selected is not the one they get.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn dir(name: &str) -> Result<PathBuf, String> {
    if !is_valid_name(name) {
        return Err(format!("{name:?} is not a usable profile name; use letters, digits, - and _"));
    }
    Ok(root().join(name))
}

/// Where the launcher keeps the 3D character of the account signed in on this
/// profile. It is the account's, so it is per profile and goes with it.
pub fn character_dir(profile_dir: &Path) -> PathBuf {
    let profile = profile_dir.file_name().unwrap_or("unnamed".as_ref());
    cordial_update::install::cache_root().join("character").join(profile)
}

/// Profiles that exist, for the settings surface to offer.
pub fn list() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_valid_name(n))
        .collect();
    names.sort();
    names
}

/// An instance's claim on a profile.
///
/// The file is deliberately held open: `flock` is tied to the open file
/// description, so closing every handle to it releases the lock. That is also
/// what makes [`Claim::hand_to`] work — see there.
#[derive(Debug)]
pub struct Claim {
    file: File,
    dir: PathBuf,
}

impl Claim {
    pub fn profile_dir(&self) -> &Path {
        &self.dir
    }

    /// Give this claim to a process about to be spawned, so that the *instance*
    /// holds it rather than the launcher: the launcher quitting while the client
    /// is still writing is the ordinary case.
    ///
    /// A `flock` belongs to the open file description, which `fork` shares and
    /// `exec` preserves. Rust sets `FD_CLOEXEC` on every `File`, so clearing it in
    /// the child, between fork and exec, is the whole mechanism. The lock is then
    /// released when that process exits, however it exits.
    ///
    /// Failing here aborts the spawn rather than launching unprotected.
    ///
    /// [`HANDED_LOCK`] is set here, not at the call site, so the marker and the
    /// descriptor cannot come apart. [`claim_for_instance`] is the far end.
    pub fn hand_to(&self, command: &mut std::process::Command) {
        let fd = self.file.as_raw_fd();
        command.env(HANDED_LOCK, fd.to_string());
        // SAFETY: `pre_exec` runs between fork and exec in the child, where the
        // only rule is that the closure must be async-signal-safe. `fcntl` is.
        // `fd` is valid in the child because the fork copied the descriptor
        // table, and `self.file` is alive in the parent until after `spawn`
        // returns.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(command, move || {
                if fcntl(fd, F_SETFD, 0 as c_int) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

/// Take this instance's claim on `name`, creating the profile if it is new.
///
/// Fails immediately if another instance holds it. **Advisory, and honestly
/// so:** `flock` does not stop a process that never asks. It stops Cordial
/// doing this by accident, which is the actual failure mode — someone launching
/// twice, not someone defeating a lock.
pub fn acquire(name: &str) -> Result<Claim, Error> {
    let dir = dir(name).map_err(Error::Unusable)?;
    std::fs::create_dir_all(&dir).map_err(|e| Error::Unusable(format!("{}: {e}", dir.display())))?;
    restrict_to_owner(&dir);

    let lock_path = dir.join(".lock");
    let file = File::create(&lock_path).map_err(|e| Error::Unusable(format!("{}: {e}", lock_path.display())))?;

    // SAFETY: `file` is open for the duration of the call and outlives it.
    if unsafe { flock(file.as_raw_fd(), LOCK_EX_NB) } != 0 {
        return Err(Error::Busy(name.to_string(), holder_of(&lock_path)));
    }
    Ok(Claim { file, dir })
}

/// Whether `name`'s profile is currently held by a live process, without
/// taking or disturbing the lock.
///
/// **A `.lock` file's existence proves nothing**: nothing deletes it, so every
/// profile ever launched keeps one. This asks the kernel with the same
/// `LOCK_EX_NB` as [`acquire`]; if it succeeds the lock is released again when
/// `file` drops, and a failed non-blocking `flock` does not touch the holder.
///
/// `false` for a profile that has never been launched.
pub fn is_held(name: &str) -> bool {
    let Ok(dir) = dir(name) else { return false };
    let Ok(file) = File::open(dir.join(".lock")) else { return false };
    // SAFETY: `file` is open for the duration of this call. Read-only access
    // is enough — `flock` locks the open file description, not a particular
    // access mode.
    unsafe { flock(file.as_raw_fd(), LOCK_EX_NB) != 0 }
}

/// Whether launching `exclude` would put a second live instance on the
/// machine — some *other* profile already has a live holder.
///
/// This is deliberately blind to `exclude` itself: a second launch on the
/// same profile is same-profile contention, which [`acquire`]'s own `flock`
/// already refuses with a message naming the holder, and that path must not
/// change. What it cannot see is two different profiles running at once,
/// which is multi-instancing and is a Roblox account risk rather than a
/// storage-corruption one — see `multi_instance_warning.rs`.
pub fn other_profile_is_running(exclude: &str) -> bool {
    list().iter().filter(|name| name.as_str() != exclude).any(|name| is_held(name))
}

/// The claim a *client* holds on the profile it runs: inherited if a launcher
/// handed one down, taken here if nobody did (`cordial-run` by hand).
///
/// **[`acquire`] alone is the wrong call for a client.** A second `open` of the
/// lock file conflicts with a `flock` already held on the first *even in the
/// process that holds it*, so a shell-launched client would be refused its own
/// profile.
///
/// So this adopts the descriptor [`HANDED_LOCK`] names:
///
/// * it is checked against `/proc/self/fd` before it is believed, so a stray
///   `CORDIAL_PROFILE_LOCK_FD` cannot make a client claim a lock it does not
///   hold;
/// * the `flock` is re-asserted on it, a no-op on the description that already
///   owns the lock;
/// * `FD_CLOEXEC` goes back on. Left clear, the lock would cross into `bwrap`
///   and `deno`, and a sandbox that outlived the client would keep the profile
///   locked.
pub fn claim_for_instance(name: &str) -> Result<Claim, Error> {
    let dir = dir(name).map_err(Error::Unusable)?;
    match adopt_handed_lock(&dir) {
        Some(file) => Ok(Claim { file, dir }),
        None => acquire(name),
    }
}

/// The descriptor a launcher handed down, if there is one and it is really it.
///
/// `None` means "take your own lock", never "you already hold one": every way
/// of failing to verify lands here, and the caller's fallback is [`acquire`],
/// which either succeeds or names whoever is holding the profile. There is no
/// path on which this reports a lock nobody took.
fn adopt_handed_lock(dir: &Path) -> Option<File> {
    let raw = std::env::var(HANDED_LOCK).ok()?;
    // Consumed rather than read. The client execs plugin sandboxes, and a
    // descriptor number is meaningless in a process that did not inherit it —
    // worse, it could name something else entirely by then.
    std::env::remove_var(HANDED_LOCK);

    let fd: c_int = raw.trim().parse().ok().filter(|fd| *fd >= 0)?;
    let expected = std::fs::canonicalize(dir.join(".lock")).ok()?;
    let actual = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
    if actual.as_deref() != Some(expected.as_path()) {
        // Loud, because it means the launcher and the client disagree about
        // which profile is being run, and the launch continues on the client's
        // answer. Taking our own lock is the honest response: if the shell's
        // descriptor really did hold this profile we will be refused by it and
        // say so, rather than proceeding on a claim we cannot see.
        tracing::warn!(
            target: "profile",
            "{HANDED_LOCK}={raw} does not name {}; taking this profile's lock instead",
            expected.display()
        );
        return None;
    }

    // SAFETY: `fd` is an open descriptor in this process — just established by
    // reading its `/proc/self/fd` link. `flock` on a descriptor is safe for any
    // value; an invalid one returns EBADF.
    if unsafe { flock(fd, LOCK_EX_NB) } != 0 {
        // Only reachable if the descriptor exists but the lock on it does not,
        // which the shell's own path cannot produce. Reported rather than
        // assumed away, and again the fallback re-asks the kernel.
        tracing::warn!(
            target: "profile",
            "the descriptor this client was handed does not hold {}; taking the lock",
            expected.display()
        );
        return None;
    }

    // SAFETY: as above. `F_SETFD` takes an int; the declaration is variadic
    // because `fcntl` is, so the argument has to be typed at the call site.
    unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) };

    // SAFETY: ownership of the descriptor transfers here, and nothing else in
    // this process holds it — it arrived across an `exec`, so there is no other
    // `File` wrapping it. From this point the lock lives exactly as long as the
    // returned `Claim`, which for a client is the whole process.
    Some(unsafe { File::from_raw_fd(fd) })
}

/// The process holding a profile's lock.
///
/// Reported so a refusal can name something the user is able to act on.
/// "Already open in another Cordial window" is accurate and useless when there
/// is no window to find, and that is the case people actually meet — see
/// [`holder_of`] for how one arises.
#[derive(Debug, Clone)]
pub struct Holder {
    pub pid: u32,
    /// `/proc/<pid>/cmdline`, NULs replaced with spaces. Empty if unreadable.
    pub command: String,
    /// How long it has been up, from the mtime of `/proc/<pid>`.
    pub running_for: Option<std::time::Duration>,
    /// `ROSEMARY_PREFIX`, read while the process was alive: once it has exited
    /// its environment is gone, but its siblings on the same prefix may not be.
    pub prefix: Option<String>,
}

impl Holder {
    /// Whether this is one of ours, and so whether offering to close it is a
    /// reasonable thing for an interface to do.
    ///
    /// Deliberately narrow. A button that terminates whichever process happens
    /// to have a file open is a button that eventually terminates something
    /// else, and recovering from that is worse than the problem it solves.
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

    /// This holder and everything that belongs with it: the supervisor above
    /// (`cordial-rosemary`, `cordial-session`), its descendants, and any other
    /// process on the same Rosemary prefix. Ending only the holder left the
    /// rest running.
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

    /// Whether any process of the family is still running.
    pub fn family_running(&self) -> bool {
        self.family().iter().any(|pid| Path::new(&format!("/proc/{pid}")).exists())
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

    /// Whether this process is gone, so a caller can wait for the profile
    /// rather than guess at how long a shutdown takes.
    ///
    /// Answered by the presence of `/proc/<pid>` rather than by re-taking the
    /// lock. Re-taking it answers a subtly different question: the lock is free
    /// the instant the descriptor closes, which is *before* the process has
    /// finished exiting, so a relaunch keyed on that would start a new client
    /// against a profile directory the old one is still unwinding through —
    /// the two-writers case this whole module exists to prevent, reintroduced
    /// by the recovery path.
    pub fn has_exited(&self) -> bool {
        !Path::new(&format!("/proc/{}", self.pid)).exists() && !self.family_running()
    }

    /// Ask this holder to stop, releasing the profile.
    ///
    /// `SIGTERM`, never `SIGKILL`. The engine is mid-session with Roblox's
    /// storage open underneath it, and the whole reason this lock exists is
    /// that half-written `appData` presents as a Cordial bug rather than as
    /// unsupported use. A signal it can act on is the difference.
    ///
    /// Refuses anything that is not `cordial-run` even though every caller is
    /// expected to check first. The check that matters is the one next to the
    /// `kill`, because the one at the call site is the one a later refactor
    /// moves away.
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

    /// Stop asking and end this holder outright, releasing the profile.
    ///
    /// Only after `ask_to_stop`'s `SIGTERM` has had its chance (see `window.rs`'s
    /// escalation thresholds). `SIGKILL` gives the engine no opportunity to finish
    /// writing `rbx-storage.db` or a cookie to the secret service.
    ///
    /// Guarded by `is_cordial` like `ask_to_stop`: this is the sharper signal, so
    /// killing the wrong process here does more damage.
    pub fn force_stop(&self) -> Result<(), String> {
        if !self.is_cordial() {
            return Err(format!(
                "process {} is not a Cordial client, so Cordial will not close it: {}",
                self.pid, self.command
            ));
        }
        for pid in self.family() {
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
        // `state` is the first field after the closing paren, so counting
        // from there rather than from the start of the line: utime is
        // proc(5)'s field 14 and stime is field 15, which land at indices 11
        // and 12 once the two already-consumed fields (pid, comm) are out of
        // the slice.
        let utime: u64 = fields.get(11)?.parse().ok()?;
        let stime: u64 = fields.get(12)?.parse().ok()?;
        Some(utime + stime)
    }

    /// The kernel function this process's main thread is blocked in, if the
    /// kernel is willing to say — `/proc/<pid>/wchan`.
    ///
    /// A thread that is actually runnable reads back empty or `"0"`, both of
    /// which are treated as "nothing to report" rather than as a wait channel
    /// literally named that. Best-effort in the same spirit as `holder_of`:
    /// some kernels gate this behind `kernel.kptr_restrict` or refuse it
    /// outright, and a missing answer here means "could not tell", never
    /// "not blocked".
    pub fn wchan(&self) -> Option<String> {
        let raw = std::fs::read_to_string(format!("/proc/{}/wchan", self.pid)).ok()?;
        let raw = raw.trim();
        if raw.is_empty() || raw == "0" {
            return None;
        }
        Some(raw.to_string())
    }
}

/// Which process has `path` open, if it can be told.
///
/// **Not `/proc/locks`**: it names the process that *acquired* the lock, which
/// after [`Claim::hand_to`] is a launcher that has usually exited. Scanning
/// `/proc/*/fd` finds whatever has the file open, which is what `flock` is tied
/// to.
///
/// A holder with no window is normal: the client outlives the launcher
/// (ADR-012) and `cordial-run`'s `--run` is a hard timer.
///
/// Best-effort: other users' and other mount namespaces' processes do not
/// match. **`None` means "could not tell", never "nobody holds it"**.
fn holder_of(path: &Path) -> Option<Holder> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        // Our own descriptor is not open yet at the point `acquire` calls this,
        // but a caller probing a profile it already holds would find itself and
        // be told it is busy with no explanation. Cheaper to skip than explain.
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
            let running_for =
                std::fs::metadata(entry.path()).and_then(|m| m.modified()).ok().and_then(|start| start.elapsed().ok());
            let mut holder = Holder { pid, command, running_for, prefix: None };
            holder.prefix = holder.rosemary_prefix();
            return Some(holder);
        }
    }
    None
}

/// Why a profile could not be claimed.
///
/// Two variants rather than one string, because the caller has to tell them
/// apart and matching on message text is how that goes wrong later. `Busy` is
/// not a fault — it is the lock doing its job, reached by double-clicking
/// launch — and the interface owes that case an offer of another profile
/// rather than an error to dismiss.
#[derive(Debug)]
pub enum Error {
    /// The profile, and whichever process holds it if that could be determined.
    Busy(String, Option<Holder>),
    Unusable(String),
}

impl Error {
    /// What to print underneath a refusal in a terminal, where there is no
    /// profile switcher to offer and the reader is holding a command line.
    ///
    /// Separate from `Display` because the same `Error` reaches a dialog, which
    /// offers another profile and a "close it and launch" button instead — a
    /// paragraph of shell recipes in an `AdwAlertDialog` would be noise.
    ///
    /// It explains itself at some length on purpose. `cordial-run` took no lock
    /// at all until 2026-08-22, so contributors and agents have been running
    /// several clients against `default` for months without being stopped;
    /// this refusal is new to them and will read as a regression unless it says
    /// why it exists and what to do instead. The recipe is the one in
    /// AGENTS.md, quoted rather than referenced so that nobody has to go and
    /// find it mid-launch.
    pub fn advice(&self) -> Option<&'static str> {
        match self {
            Error::Busy(..) => Some(
                "A profile is one account's Roblox storage, and two clients writing one \
                 storage directory corrupt it (ADR-012). This is a refusal, not a crash.\n\n\
                 To run a second client alongside the first, give it a profile of its own:\n\
                 \n    cordial-run --profile <another-name> ...\n\n\
                 or a whole data root of its own, which is what this repository asks agents \
                 and test runs to do:\n\
                 \n    XDG_DATA_HOME=~/.cache/cordial-<yours> cordial-run ...\n\n\
                 To take this profile back instead, close the client holding it — named \
                 above, when Cordial could see which process that is.",
            ),
            Error::Unusable(_) => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Busy(name, holder) => {
                write!(f, "profile {name:?} is already open in another Cordial client")?;
                if let Some(holder) = holder {
                    write!(f, " (process {}", holder.pid)?;
                    if let Some(text) = holder.running_for_text() {
                        write!(f, ", running for {text}")?;
                    }
                    write!(f, ")")?;
                }
                write!(f, "; use a different profile, or close that one first")
            }
            Error::Unusable(message) => f.write_str(message),
        }
    }
}

/// The engine's own directory, `<profile>/data`, and what removing it costs.
///
/// **Not "the cache", though that is most of it.** It also holds the engine's
/// `LocalStorage`, `rbx-storage.db` and `ClientSettings`, so a control that
/// deletes it must say so. It does not hold the sign-in (the secret service
/// does) or Cordial's own per-profile files, which sit beside it.
///
/// Removing the whole directory is what was measured to clear the signed-in
/// startup freeze; which part matters is unknown
/// (`docs/analysis/startup-freeze-capture.md`).
pub fn engine_data_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join("data")
}

/// Everything "stored data" means for a profile: the phone build's, the Quest
/// build's and the macOS client's prefix, each with the name it is moved aside
/// to while it is deleted.
///
/// Always the profile's own prefix, never `ROSEMARY_PREFIX`: that variable can
/// point at a prefix shared with something else, which is not this profile's to
/// delete. Cordial (rosemary) keeps its Roblox settings, caches and cookies
/// there; the saved sign-in lives in the secret store and is handed to the
/// client again at the next launch.
fn stored_data(profile_dir: &Path) -> [(PathBuf, &'static str); 3] {
    [
        (engine_data_dir(profile_dir), "data.clearing"),
        (engine_data_dir(&engine_root(profile_dir, Build::Quest)), "quest-data.clearing"),
        (profile_dir.join("rosemary").join("prefix"), "rosemary-prefix.clearing"),
    ]
}

/// Bytes of [`stored_data`], or 0 if it is absent or unreadable.
///
/// Best effort: this exists to put a number on a button, and a dialog that
/// refused to open because a directory walk hit a permission error would be
/// worse than one that under-reports.
pub fn engine_data_bytes(profile_dir: &Path) -> u64 {
    fn walk(dir: &Path, total: &mut u64) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                walk(&e.path(), total);
            } else {
                *total = total.saturating_add(meta.len());
            }
        }
    }
    let mut total = 0;
    for (dir, _) in stored_data(profile_dir) {
        walk(&dir, &mut total);
    }
    total
}

/// Delete a profile's [`stored_data`], returning what it freed.
///
/// Takes the profile's claim itself and holds it until it is done: a client can
/// start while the question "clear it?" is on the screen, and it must not lose
/// its storage while it runs.
///
/// **Renamed aside first, then deleted.** A half-removed `data/` is worse than
/// either state -- the engine would find some of its files and not others, and
/// this project has spent a day on a bug that presents as exactly that kind of
/// inconsistency. The rename is atomic within the profile, so an interrupted
/// call leaves either the old directory or none, never half of one.
pub fn clear_engine_data(name: &str) -> Result<u64, String> {
    let claim = acquire(name).map_err(|e| e.to_string())?;
    let profile_dir = claim.profile_dir();
    let freed = engine_data_bytes(profile_dir);
    for (dir, aside_name) in stored_data(profile_dir) {
        if !dir.exists() {
            continue;
        }
        let aside = profile_dir.join(aside_name);
        let _ = std::fs::remove_dir_all(&aside);
        std::fs::rename(&dir, &aside).map_err(|e| format!("{}: {e}", dir.display()))?;
        std::fs::remove_dir_all(&aside).map_err(|e| format!("{}: {e}", aside.display()))?;
    }
    Ok(freed)
}

/// Which Roblox build an instance runs, as far as the profile's layout cares.
///
/// [ADR-053](../../../docs/adr/ADR-053-vr-is-a-mode-of-the-android-runtime.md):
/// one profile serves the phone build and the Quest build, and the two share
/// everything that is the *account* -- the lock, the saved sign-in (keyed in
/// the secret service by this directory's path, so it carries over with no
/// copying), flags, plugin grants -- and keep apart what is the *engine's*:
/// `data/` and `run/`. They are different engine versions (2.737 phone against
/// 2.740 Quest, measured) and the Quest build writes VR state into
/// `GlobalBasicSettings_13.xml` (`VREnabled`, `HasEverUsedVR`) that the phone
/// build reads with other semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Build {
    Phone,
    Quest,
}

/// The subdirectory holding the Quest build's engine storage.
pub const QUEST_STORAGE: &str = "quest";

/// Where `build`'s engine storage hangs off `profile_dir`: the profile itself
/// for the phone build, exactly as before, and `quest/` for the Quest build.
///
/// The phone build keeps the top level so an existing profile is untouched by
/// the VR mode existing at all: nothing moves, and a profile that is never
/// used for VR never gains a `quest/` directory.
pub fn engine_root(profile_dir: &Path, build: Build) -> PathBuf {
    match build {
        Build::Phone => profile_dir.to_path_buf(),
        Build::Quest => profile_dir.join(QUEST_STORAGE),
    }
}

/// Move Quest storage written before [`Build`] existed into `quest/`, once
/// (ADR-053).
///
/// Only on evidence: `GlobalBasicSettings_13.xml` recording `HasEverUsedVR` as
/// true, which the Quest build writes. **INFERRED:** that no phone build ever
/// writes it true.
///
/// Leaves a profile alone when `quest/` already exists, so it cannot clobber
/// Quest storage used since. Called by the client with the profile lock held,
/// before anything opens engine storage.
pub fn migrate_quest_storage(profile_dir: &Path) -> std::io::Result<bool> {
    let quest = engine_root(profile_dir, Build::Quest);
    if quest.exists() || !written_by_quest_build(profile_dir) {
        return Ok(false);
    }
    std::fs::create_dir_all(&quest)?;
    for name in ["data", "run"] {
        let from = profile_dir.join(name);
        if from.exists() {
            std::fs::rename(&from, quest.join(name))?;
        }
    }
    Ok(true)
}

fn written_by_quest_build(profile_dir: &Path) -> bool {
    let settings = engine_data_dir(profile_dir).join("files/appData/GlobalBasicSettings_13.xml");
    let Ok(text) = std::fs::read_to_string(settings) else { return false };
    // `<bool name="HasEverUsedVR">true</bool>`, the engine's own shape.
    text.split("name=\"HasEverUsedVR\">").nth(1).is_some_and(|rest| rest.starts_with("true<"))
}

/// The Roblox version this profile is pinned to, if it names one.
///
/// A plain file holding a version string, beside `flags.json` and
/// `plugin-grants.json` -- per-profile configuration, which is what
/// [ADR-013](../../../docs/adr/ADR-013-per-profile-configuration.md) says this
/// is. Text rather than JSON because it is one scalar and a document with one
/// key in it is a format to keep compatible for no gain;
/// `cordial_update::cache` writes its `.version` the same way, for the same
/// reason.
pub const PIN: &str = "roblox-version";

/// Which Roblox build this profile insists on, or `None` to follow whichever is
/// current.
///
/// **`None` is the ordinary state and the one almost everybody wants.** A
/// profile that follows the current build gets updates without being asked,
/// which is what happens today and what should keep happening; a pin is a
/// deliberate act by somebody a Roblox update broke.
pub fn pinned_version(profile_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(profile_dir.join(PIN)).ok()?;
    let trimmed = text.trim().to_string();
    // Validated on the way out, not only on the way in. This file is in the
    // user's own data directory and can be edited by hand, and a version read
    // from it is joined onto a path -- so it gets the same check a version
    // scanned out of a binary gets, at the point of use.
    (cordial_update::store::is_valid_version(&trimmed)).then_some(trimmed)
}

/// Pin this profile to a version, or clear the pin with `None`.
pub fn set_pinned_version(profile_dir: &Path, version: Option<&str>) -> Result<(), String> {
    let path = profile_dir.join(PIN);
    match version {
        None => match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        },
        Some(version) => {
            if !cordial_update::store::is_valid_version(version) {
                return Err(format!("{version:?} is not a Roblox version"));
            }
            std::fs::create_dir_all(profile_dir).map_err(|e| format!("{}: {e}", path.display()))?;
            std::fs::write(&path, version).map_err(|e| format!("{}: {e}", path.display()))
        }
    }
}

/// The Roblox build this profile's client was last started on.
///
/// A plain file beside [`PIN`], written when the client is spawned. A profile
/// recorded nothing about the build that last ran it, so moving it to an older
/// one could not be noticed ([ADR-054](../../../docs/adr/ADR-054-cordial-owns-its-roblox-builds.md)).
/// Per-profile `data/` is not snapshotted and is not touched by a move between
/// builds; this only lets the Version page say what is being moved from.
pub const LAST_BUILD: &str = "last-roblox-version";

/// The build the profile last ran, if one was recorded and still reads as a
/// version.
pub fn last_roblox_version(profile_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(profile_dir.join(LAST_BUILD)).ok()?;
    let trimmed = text.trim().to_string();
    cordial_update::store::is_valid_version(&trimmed).then_some(trimmed)
}

/// Record that this profile's client was started on `version`.
pub fn record_last_roblox_version(profile_dir: &Path, version: &str) -> Result<(), String> {
    if !cordial_update::store::is_valid_version(version) {
        return Err(format!("{version:?} is not a Roblox version"));
    }
    let path = profile_dir.join(LAST_BUILD);
    std::fs::write(&path, version).map_err(|e| format!("{}: {e}", path.display()))
}

/// What to say when a profile that last ran `last` is about to run `target`,
/// or `None` when there is nothing to say.
///
/// **Only for an older build.** The same build and a newer one are the
/// ordinary cases and a warning there would be noise. Nothing measured says a
/// same-flavour downgrade corrupts anything -- ADR-053 measured different
/// caches and settings keys across phone and Quest builds only -- so this is
/// worded as what is not known, and says what clears the stored data.
/// **INFERRED** that an older build may not understand what a newer one saved.
pub fn downgrade_warning(last: Option<&str>, target: &str) -> Option<String> {
    let last = last?;
    (cordial_update::store::compare(target, last) == std::cmp::Ordering::Less).then(|| {
        format!(
            "This profile last ran Roblox {last}. An older build may not understand what a newer \
             one saved. Cordial has not measured what happens; Settings, Roblox, Stored data \
             clears it."
        )
    })
}

/// Every version any profile has pinned.
///
/// What the store must not prune. Collected across all profiles rather than
/// just the one being launched, because a prune triggered by an update in one
/// profile would otherwise take the build another profile is pinned to, and
/// the symptom -- a launch that fails on a missing directory, in a profile
/// nobody had touched -- gives no hint of the cause.
pub fn all_pinned_versions() -> Vec<String> {
    let mut pinned: Vec<String> =
        list().iter().filter_map(|name| dir(name).ok()).filter_map(|d| pinned_version(&d)).collect();
    pinned.sort();
    pinned.dedup();
    pinned
}

/// What deleting a profile left undone, for the caller to say.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Removed {
    /// Set when the desktop keyring could not be reached, so a session token
    /// kept there for this profile could not be erased. The files are gone.
    pub keyring_unreached: Option<String>,
}

/// Why a profile was not deleted.
#[derive(Debug)]
pub enum RemoveError {
    /// No such profile.
    Missing,
    /// Open in a running client, or not usable. Deleting a profile a client is
    /// writing to is the two-writers corruption ADR-012 exists to prevent, and
    /// the same lock that guards a launch refuses it.
    Claim(Error),
    /// The saved sign-in could not be erased, so **nothing was deleted**.
    Erase(String),
    /// The sign-in is gone and the directory could not be removed.
    Delete(String),
}

impl std::fmt::Display for RemoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoveError::Missing => f.write_str("there is no such profile"),
            RemoveError::Claim(e) => write!(f, "{e}"),
            RemoveError::Erase(e) => write!(f, "{e}. Nothing was deleted."),
            RemoveError::Delete(e) => write!(f, "{e}"),
        }
    }
}

/// Delete a profile: its saved sign-in, settings, FastFlags, plugin grants,
/// window state and Roblox's own data for it.
///
/// **The saved sign-in is erased first, from the keyring as well.** Keyring
/// entries are keyed by the profile's directory (`secrets::attributes`), so
/// deleting the directory alone would leave a live token that a later profile
/// in the same place would inherit. If either erase fails, nothing is deleted.
///
/// The profile's lock is taken as a launch takes it, so a running profile is
/// refused. The directory is renamed aside before removal, so an interrupted
/// deletion leaves no half-profile under the old name; `list` does not offer
/// the leftover and the next attempt clears it.
///
/// It does not choose the new "current" profile: the caller must.
///
/// Adapted from DamnShabu/stacked's `remove_profile` (GPL-3.0-or-later).
pub fn remove(name: &str) -> Result<Removed, RemoveError> {
    remove_with(name, || match crate::secrets::usable() {
        Ok(()) => (crate::secrets::Store::Keyring, None),
        Err(why) => (crate::secrets::Store::File, Some(why)),
    })
}

/// [`remove`] with the choice of secret store made by the caller, so the file
/// branch is testable without a session bus.
pub fn remove_with(
    name: &str,
    pick_store: impl FnOnce() -> (crate::secrets::Store, Option<String>),
) -> Result<Removed, RemoveError> {
    if !list().iter().any(|n| n == name) {
        return Err(RemoveError::Missing);
    }
    let claim = acquire(name).map_err(RemoveError::Claim)?;
    let dir = claim.profile_dir().to_path_buf();
    let (store, keyring_unreached) = pick_store();
    for kind in [crate::secrets::Kind::Cookies, crate::secrets::Kind::Identity] {
        crate::secrets::erase(store, &dir, kind)
            .map_err(|e| RemoveError::Erase(format!("could not erase the saved {}: {e}", kind.name())))?;
    }
    // Outside the profile, and it shows what was played on it.
    if let Err(e) = crate::play_history::clear(&dir) {
        return Err(RemoveError::Delete(format!("could not delete the play history: {e}")));
    }
    match std::fs::remove_dir_all(character_dir(&dir)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(RemoveError::Delete(format!("could not delete the kept character: {e}")));
        }
        _ => {}
    }
    let aside = dir.with_file_name(format!(".{name}.removing"));
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::rename(&dir, &aside)
        .and_then(|()| std::fs::remove_dir_all(&aside))
        .map_err(|e| RemoveError::Delete(format!("{}: {e}", dir.display())))?;
    drop(claim);
    Ok(Removed { keyring_unreached })
}

/// A size for a sentence.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GB", 1_000_000_000), ("MB", 1_000_000), ("kB", 1_000)];
    for (unit, scale) in UNITS {
        if bytes >= scale {
            return format!("{:.1} {unit}", bytes as f64 / scale as f64);
        }
    }
    format!("{bytes} bytes")
}

/// Move a pre-ADR-012 layout (`cordial/instances/default`) into place, once.
/// The launcher points `CORDIAL_FILES_DIR` at the profile, so without this the
/// first launch starts empty and presents as signed out.
///
/// Runs only when the old path exists and the new one does not, so it cannot
/// clobber a profile already used.
///
/// **Deferred while a client is running.** The legacy layout was never locked,
/// so a rename could land under a live, signed-in engine. Deferring costs one
/// launch against an empty profile; getting it wrong costs a session.
pub fn migrate_legacy_layout() -> Option<PathBuf> {
    let legacy = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial/instances/default");
    move_legacy(&legacy, root().join("default"), a_client_is_running)
}

/// [`migrate_legacy_layout`] with its paths and its question passed in, so a
/// test neither moves a real profile nor depends on whether a game is open.
fn move_legacy(legacy: &Path, target: PathBuf, client_running: fn() -> bool) -> Option<PathBuf> {
    if !legacy.is_dir() || target.exists() {
        return None;
    }
    if client_running() {
        tracing::info!(
            target: "profile",
            "leaving {} where it is; a client is still running against it (ADR-012)",
            legacy.display()
        );
        return None;
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    match std::fs::rename(legacy, &target) {
        Ok(()) => {
            // The legacy directory was created with the old umask, so tighten it
            // on the way in rather than inheriting a world-readable cookie.
            restrict_to_owner(&target);
            tracing::info!(target: "profile", "moved {} to {} (ADR-012)", legacy.display(), target.display());
            Some(target)
        }
        // A cross-device rename is the one plausible failure. Leaving the old
        // directory in place and saying so beats a half-copied login.
        Err(e) => {
            tracing::warn!(
                target: "profile",
                "could not move {} to {} ({e}); the old location is untouched",
                legacy.display(),
                target.display()
            );
            None
        }
    }
}

/// Whether any `cordial-run` is up, by asking `/proc` rather than by keeping a
/// record that could be stale. Only used to decide whether it is safe to move a
/// directory nothing has locked; a false negative costs a deferred migration.
fn a_client_is_running() -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    entries
        .flatten()
        .any(|e| std::fs::read_to_string(e.path().join("comm")).is_ok_and(|comm| comm.trim() == "cordial-run"))
}

/// Make a profile directory readable only by its owner.
///
/// Roblox keeps its session cookie inside the profile, so the directory holds a
/// live credential even though Cordial itself never reads or handles one.
/// `create_dir_all` applies the process umask, which on a normal desktop yields
/// `0755` — world-readable, so any other account on the machine could take the
/// session. ADR-012 records this as the whole of Cordial's credential handling,
/// deliberately, and it has to hold whichever process creates the directory
/// first. The launcher now usually does.
///
/// Best-effort: a filesystem without Unix permissions is not a reason to refuse
/// to launch.
fn restrict_to_owner(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.mode() & 0o077 != 0 {
            perms.set_mode(0o700);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// `CORDIAL_PROFILE_ROOT` is process-wide and cargo runs a test binary's
    /// tests in parallel threads of one process, so two tests pointing it at
    /// different scratch directories will interleave and read each other's.
    /// Same local-per-file pattern `install.rs` and `profile_switcher.rs`
    /// already use in `cordial-shell`'s binary; this module's tests are compiled
    /// into `cordial-host-core`'s own test binary, so this mutex only has
    /// to cover this file's own tests, not theirs.
    static ENV: Mutex<()> = Mutex::new(());

    fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("cordial-shell-profile-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        std::env::set_var("CORDIAL_PROFILE_ROOT", &p);
        // Beside it, since everything inside is a profile. Deleting one deletes
        // from the cache too, and that must not be the user's own.
        let cache = p.with_extension("cache");
        let _ = std::fs::remove_dir_all(&cache);
        std::env::set_var("XDG_CACHE_HOME", &cache);
        (p, guard)
    }

    /// A profile nobody has ever held. Taking and dropping a claim made one too,
    /// but a child another test was spawning could still hold a copy of that
    /// lock until its `exec`, and the deletion then found the profile busy.
    fn create(name: &str) {
        std::fs::create_dir_all(dir(name).unwrap()).unwrap();
    }

    fn file_store() -> (crate::secrets::Store, Option<String>) {
        (crate::secrets::Store::File, None)
    }

    #[test]
    fn deleting_a_profile_removes_its_directory_and_its_saved_sign_in() {
        let (root, _g) = scratch("remove");
        create("gone");
        create("kept");
        let dir = dir("gone").unwrap();
        std::fs::write(dir.join("cookies"), "session").unwrap();
        std::fs::write(dir.join("identity"), "who").unwrap();
        std::fs::create_dir_all(dir.join("data/files")).unwrap();
        std::fs::write(dir.join("data/files/x"), "y").unwrap();
        let characters = ["gone", "kept"].map(|name| character_dir(&root.join(name)));
        for character in &characters {
            std::fs::create_dir_all(character).unwrap();
            std::fs::write(character.join("avatar"), "who").unwrap();
        }

        assert_eq!(remove_with("gone", file_store).unwrap(), Removed::default());

        assert!(!dir.exists(), "the directory must be gone");
        assert_eq!(characters.map(|c| c.exists()), [false, true], "and its character in the cache");
        assert_eq!(list(), vec!["kept".to_string()], "only the named profile goes");
        assert!(!root.join(".gone.removing").exists(), "no half-deleted directory is left behind");
    }

    #[test]
    fn a_profile_that_is_open_is_refused_and_untouched() {
        let (_root, _g) = scratch("remove-busy");
        let running = acquire("live").unwrap();
        std::fs::write(dir("live").unwrap().join("cookies"), "session").unwrap();
        assert!(matches!(remove_with("live", file_store), Err(RemoveError::Claim(Error::Busy(..)))));
        assert!(dir("live").unwrap().join("cookies").is_file(), "a refused deletion must delete nothing");
        drop(running);
    }

    #[test]
    fn a_profile_that_does_not_exist_is_missing_and_is_not_created() {
        let (_root, _g) = scratch("remove-missing");
        assert!(matches!(remove_with("nothing", file_store), Err(RemoveError::Missing)));
        assert!(list().is_empty(), "asking to delete must not create it");
    }

    /// A previous deletion that died between the rename and the removal.
    #[test]
    fn an_interrupted_deletion_does_not_block_the_next() {
        let (root, _g) = scratch("remove-leftover");
        create("again");
        std::fs::create_dir_all(root.join(".again.removing/data")).unwrap();
        remove_with("again", file_store).unwrap();
        assert!(!root.join(".again.removing").exists());
        assert!(!list().contains(&"again".to_string()));
    }

    /// **Needs a session bus and a Secret Service**, and writes one entry
    /// keyed by a scratch path into it, which the deletion removes again. Run
    /// with `--ignored` on a desktop session; it is the branch the file tests
    /// cannot reach.
    #[test]
    #[ignore = "uses the desktop's Secret Service"]
    fn deleting_a_profile_erases_its_keyring_session() {
        use crate::secrets::{Kind, Store};
        if crate::secrets::usable().is_err() {
            eprintln!("no usable Secret Service here; nothing was tested");
            return;
        }
        let (_root, _g) = scratch("remove-keyring");
        create("signed-in");
        let dir = dir("signed-in").unwrap();
        crate::secrets::save(Store::Keyring, &dir, Kind::Cookies, "a session token").unwrap();
        assert_eq!(crate::secrets::load(Store::Keyring, &dir, Kind::Cookies).as_deref(), Some("a session token"));

        remove("signed-in").unwrap();

        // The directory is gone, so read the same key back through the service.
        assert_eq!(
            crate::secrets::load(Store::Keyring, &dir, Kind::Cookies),
            None,
            "the token must not outlive the profile"
        );
    }

    #[test]
    fn a_name_cannot_escape_the_profile_root() {
        assert!(!is_valid_name("../../etc"));
        assert!(!is_valid_name("/absolute"));
        assert!(!is_valid_name("has/slash"));
        assert!(!is_valid_name(""));
        assert!(is_valid_name("default"));
        assert!(is_valid_name("alt_account-2"));
    }

    #[test]
    fn a_second_instance_cannot_take_a_held_profile() {
        let (_root, _g) = scratch("held");
        let first = acquire("default").expect("first instance takes the profile");
        let second = acquire("default");
        assert!(matches!(second, Err(Error::Busy(..))), "a second instance must be refused");
        assert!(second.unwrap_err().to_string().contains("already open"));
        drop(first);
    }

    #[test]
    fn a_profile_is_not_readable_by_other_users() {
        let (_root, _g) = scratch("perms");
        let claim = acquire("default").unwrap();
        let mode = std::fs::metadata(claim.profile_dir()).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "profile must not be group- or world-accessible");
    }

    #[test]
    fn a_spawned_instance_holds_the_claim_after_the_launcher_lets_go() {
        // The point of `hand_to`, and the reason it is worth a test that spawns
        // a real process: the shell exits all the time while a client is still
        // running, and if the lock went with it the profile would be claimable
        // by a second instance mid-session. `sleep` stands in for cordial-run
        // because what is being tested is the descriptor, not the engine.
        let (_root, _g) = scratch("handoff");
        let claim = acquire("default").unwrap();

        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        claim.hand_to(&mut command);
        let mut child = command.spawn().expect("sleep is on PATH");

        // The launcher letting go is the whole scenario; without this the test
        // would pass on the parent's own lock and prove nothing.
        drop(claim);

        let refused = acquire("default");
        assert!(refused.is_err(), "the spawned instance must still hold the profile");

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn a_refusal_names_the_process_actually_holding_the_profile() {
        // The PID in that message is the entire recovery path for somebody who
        // cannot find a window to close, so it has to be the process with the
        // descriptor rather than the one that opened it. This is the same
        // hand-off shape as the test above precisely because that is where the
        // obvious implementation goes wrong: `/proc/locks` would name the
        // launcher, which by this point in the scenario has let go.
        let (_root, _g) = scratch("holder");
        let claim = acquire("default").unwrap();

        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        claim.hand_to(&mut command);
        let mut child = command.spawn().expect("sleep is on PATH");
        drop(claim);

        let Err(Error::Busy(_, holder)) = acquire("default") else {
            panic!("a held profile must be refused");
        };
        let holder = holder.expect("a holder in this process's own namespace is identifiable");
        assert_eq!(holder.pid, child.id(), "the refusal must name the descriptor's owner");
        assert!(holder.command.contains("sleep"), "{}", holder.command);

        // And the guard that keeps the "Close It and Launch" button honest:
        // `sleep` is not a client, so Cordial must neither offer to close it
        // nor do so if asked. A button that signals whatever holds a file open
        // is one that eventually signals something else.
        assert!(!holder.is_cordial());
        assert!(holder.ask_to_stop().is_err(), "Cordial must refuse to signal a process it did not start");

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn the_claim_is_released_when_that_instance_exits() {
        // The other half: a lock nobody can ever release is worse than no lock,
        // because the recovery is to find and delete a file. `flock` is tied to
        // the open file description, so the kernel does this on exit — but only
        // if nothing else is holding the descriptor, which is what this checks.
        let (_root, _g) = scratch("released");
        let claim = acquire("default").unwrap();
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        claim.hand_to(&mut command);
        let mut child = command.spawn().unwrap();
        drop(claim);

        let _ = child.kill();
        let _ = child.wait();

        assert!(acquire("default").is_ok(), "the profile must be reusable once the instance is gone");
    }

    /// A stand-in for `cordial-run`: a second process that claims a profile
    /// through [`claim_for_instance`], exactly as the client does.
    ///
    /// **It has to be a real process, and it has to be this code.** The
    /// mechanism under test is a descriptor crossing an `exec` and a `flock`
    /// belonging to an open file description rather than to a process; neither
    /// survives being modelled in-process, and the failure this whole change
    /// fixes was precisely that the client's half was never run at all. `sleep`
    /// serves for the tests above because there what is tested is the
    /// descriptor; here what is tested is what the client *does* with it, so
    /// the test binary re-executes itself with a filter that selects this one
    /// ignored test. Ignored so an ordinary `cargo test` skips it, and it
    /// returns immediately when nobody set the environment that drives it.
    #[test]
    #[ignore = "spawned as a child by the claim tests; it is not a test on its own"]
    fn instance_helper() {
        let Ok(name) = std::env::var("CORDIAL_TEST_CLAIM") else { return };
        let report = PathBuf::from(std::env::var("CORDIAL_TEST_REPORT").unwrap());
        match claim_for_instance(&name) {
            Ok(claim) => {
                // Before the report, so the parent cannot look for the
                // grandchild's inherited descriptor before it exists.
                let grandchild = std::env::var_os("CORDIAL_TEST_GRANDCHILD")
                    .map(|_| std::process::Command::new("sleep").arg("10").spawn().unwrap());
                std::fs::write(&report, format!("claimed {}", claim.profile_dir().display())).unwrap();
                if grandchild.is_some() {
                    // Exit while it lives: whether the lock goes with this
                    // process is the question.
                    return;
                }
                // Long enough for the parent to make its assertions and kill
                // this, short enough that a parent which panicked first does
                // not leave a process behind for the rest of the day.
                std::thread::sleep(std::time::Duration::from_secs(20));
                drop(claim);
            }
            Err(e) => {
                let advice = e.advice().unwrap_or_default();
                std::fs::write(&report, format!("refused {e}\n{advice}")).unwrap();
            }
        }
    }

    /// Start [`instance_helper`] in a process of its own, optionally handing it
    /// `claim` the way `launch.rs` hands one to `cordial-run`.
    fn spawn_instance(
        tag: &str,
        name: &str,
        handed: Option<&Claim>,
        grandchild: bool,
    ) -> (std::process::Child, PathBuf) {
        let report = std::env::temp_dir().join(format!("cordial-shell-claim-report-{tag}"));
        let _ = std::fs::remove_file(&report);

        let mut command =
            std::process::Command::new(std::env::current_exe().expect("a test binary knows its own path"));
        command
            .args(["--exact", "profile::tests::instance_helper", "--ignored", "--test-threads=1"])
            .env("CORDIAL_TEST_CLAIM", name)
            .env("CORDIAL_TEST_REPORT", &report)
            // `CORDIAL_PROFILE_ROOT` is inherited, which is what points the
            // child at this test's scratch directory rather than at a real one.
            .stdout(std::process::Stdio::null());
        if grandchild {
            command.env("CORDIAL_TEST_GRANDCHILD", "1");
        }
        match handed {
            Some(claim) => claim.hand_to(&mut command),
            // A hand-run client, so the marker must be absent however this test
            // process was started.
            None => {
                command.env_remove(HANDED_LOCK);
            }
        }
        let child = command.spawn().expect("the test binary re-executes");
        (child, report)
    }

    /// What the helper wrote, once it has written it.
    fn report(path: &Path) -> String {
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(path) {
                if !text.is_empty() {
                    return text;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the spawned instance never reported (looked for {})", path.display());
    }

    #[test]
    fn a_client_handed_a_lock_adopts_it_rather_than_refusing_itself() {
        // The crux of the whole mechanism. `flock` is tied to the open file
        // description, so a client that called `acquire` unconditionally would
        // open the lock file a second time and be refused by the lock it is
        // already holding — every shell launch would fail. Adoption is what
        // makes "claim when nobody handed you one" safe to say.
        let (_root, _g) = scratch("adopt");
        let claim = acquire("default").unwrap();
        let (mut child, report_path) = spawn_instance("adopt", "default", Some(&claim), false);
        drop(claim);

        let text = report(&report_path);
        assert!(text.starts_with("claimed"), "the handed-down lock must be adopted: {text}");

        // And it is really held, by the child, after the launcher let go.
        let Err(Error::Busy(_, holder)) = acquire("default") else {
            panic!("the instance must still hold the profile");
        };
        assert_eq!(
            holder.expect("a holder in our own namespace is identifiable").pid,
            child.id(),
            "the adopted claim must belong to the instance, not to the launcher"
        );

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn a_client_nobody_handed_a_lock_takes_one() {
        // The bug this change fixes: `cordial-run --profile X` is a documented
        // invocation and it took no lock at all, so four engines ran against
        // one profile on 2026-08-22 and not one was refused.
        let (_root, _g) = scratch("selfclaim");
        let (mut child, report_path) = spawn_instance("selfclaim", "default", None, false);
        assert!(report(&report_path).starts_with("claimed"));

        let Err(Error::Busy(_, holder)) = acquire("default") else {
            panic!("a hand-run client must hold its own profile");
        };
        assert_eq!(holder.expect("identifiable").pid, child.id());

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn a_second_hand_run_client_is_refused_and_told_what_to_do() {
        // Loud, specific, and not a crash. Everyone who has been running two
        // clients against `default` starts being refused here, so the refusal
        // has to carry its own explanation — see `Error::advice`.
        let (_root, _g) = scratch("refused");
        let held = acquire("default").expect("the first claim is free");
        let (mut child, report_path) = spawn_instance("refused", "default", None, false);

        let text = report(&report_path);
        assert!(text.starts_with("refused"), "{text}");
        assert!(text.contains("already open"), "{text}");
        assert!(text.contains(&format!("process {}", std::process::id())), "{text}");
        assert!(text.contains("XDG_DATA_HOME"), "{text}");
        assert!(text.contains("--profile"), "{text}");

        let _ = child.wait();
        drop(held);
    }

    #[test]
    fn a_clients_claim_dies_with_it_however_it_dies() {
        // Killed, not asked to stop: a lock that survives its holder is worse
        // than no lock, because the recovery is to find and delete a file.
        let (_root, _g) = scratch("clientexit");
        let (mut child, report_path) = spawn_instance("clientexit", "default", None, false);
        assert!(report(&report_path).starts_with("claimed"));
        let _ = child.kill();
        let _ = child.wait();

        acquire("default").expect("the profile must be free once the instance is gone");
    }

    #[test]
    fn a_plugin_sandbox_does_not_inherit_the_profile_lock() {
        // `hand_to` clears FD_CLOEXEC to get the lock across one exec, and the
        // client puts it back. Without that the descriptor keeps crossing:
        // `cordial_plugins::sandbox` execs `bwrap` and `deno`, and a sandbox
        // outliving the client would hold the profile with nothing running
        // against it — recoverable only by killing a process whose connection
        // to Roblox is not obvious from its command line.
        //
        // Handed a lock rather than taking one, because that is the only shape
        // in which the flag is clear to begin with: a lock this client opened
        // itself is `FD_CLOEXEC` from birth, so acquiring would test nothing.
        let (_root, _g) = scratch("cloexec");
        let claim = acquire("default").unwrap();
        let (mut child, report_path) = spawn_instance("cloexec", "default", Some(&claim), true);
        drop(claim);
        assert!(report(&report_path).starts_with("claimed"));
        let _ = child.wait(); // It exits immediately, leaving its `sleep` up.

        // The grandchild is still running; the claim must not be.
        acquire("default").expect("a sandbox must not keep the profile after the client exits");
    }

    #[test]
    fn a_stale_marker_is_not_believed() {
        // `CORDIAL_PROFILE_LOCK_FD` left in somebody's environment must not
        // make a client announce a lock it does not hold. Checked against
        // /proc/self/fd rather than trusted, so this falls through to taking a
        // real lock — which succeeds here, and would name the holder if one
        // existed.
        let (_root, _g) = scratch("stale");
        std::env::set_var(HANDED_LOCK, "1"); // stdout: open, and not the lock.
        let claim = claim_for_instance("default").expect("a free profile is still claimable");
        assert_eq!(claim.profile_dir(), dir("default").unwrap());
        assert!(
            std::env::var_os(HANDED_LOCK).is_none(),
            "the marker must be consumed, or a plugin sandbox inherits a meaningless one"
        );
        // And it is a real lock, not a wrapper around fd 1.
        assert!(matches!(acquire("default"), Err(Error::Busy(..))));
        drop(claim);
    }

    #[test]
    fn a_stale_lock_file_with_no_holder_is_not_held() {
        // The case that makes file-existence the wrong instrument: every
        // profile keeps its `.lock` after the process that made it exits, so
        // a bare file here has to read as "not held" or every launch on this
        // machine would warn. `fuser` on a real profile directory agrees:
        // no holder, same file.
        let (_root, _g) = scratch("stale-is-held");
        let dir = dir("default").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".lock"), b"").unwrap();
        assert!(!is_held("default"), "a lock file with nothing holding it must not read as running");
    }

    #[test]
    fn a_profile_never_launched_is_not_held() {
        let (_root, _g) = scratch("never-launched-is-held");
        assert!(!is_held("nobody-has-run-this"));
    }

    #[test]
    fn a_live_holder_is_detected_without_disturbing_it() {
        // The other half: a real holder must be seen, and the probe that sees
        // it must not take its lock away. `sleep` stands in for `cordial-run`
        // for the same reason it does throughout this file — the mechanism
        // under test is the descriptor and the flock, not the engine.
        let (_root, _g) = scratch("live-is-held");
        let claim = acquire("default").unwrap();
        let mut command = std::process::Command::new("sleep");
        command.arg("10");
        claim.hand_to(&mut command);
        let mut child = command.spawn().expect("sleep is on PATH");
        drop(claim);

        assert!(is_held("default"), "a live holder must be detected");
        // Not disturbed: the child still holds the profile, so an ordinary
        // acquire is still refused after the probe.
        assert!(matches!(acquire("default"), Err(Error::Busy(..))));

        let _ = child.kill();
        let _ = child.wait();

        // And once the holder is actually gone, the same probe reports free —
        // proving this reads the kernel's live state rather than a cached
        // guess made the first time it was asked.
        let mut freed = false;
        for _ in 0..50 {
            if !is_held("default") {
                freed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(freed, "the lock must read as free once its holder has exited");
    }

    #[test]
    fn other_profile_is_running_ignores_the_profile_being_launched() {
        // The whole point of the distinction in the module doc comment:
        // launching "default" again while "default" is already running is
        // same-profile contention, which `acquire` already refuses, and must
        // not also trip the multi-instance warning. Launching a different
        // profile while "default" runs is the case the warning exists for.
        let (_root, _g) = scratch("other-running");
        let claim = acquire("default").unwrap();
        let mut command = std::process::Command::new("sleep");
        command.arg("10");
        claim.hand_to(&mut command);
        let mut child = command.spawn().expect("sleep is on PATH");
        drop(claim);

        assert!(!other_profile_is_running("default"), "a profile must not be 'other' to itself");
        assert!(other_profile_is_running("alt"), "a different, live profile must be seen");

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn different_profiles_do_not_contend() {
        // Multi-instance is the point: two windows on two profiles is the
        // supported shape and must not block. Moved here from
        // `cordial_runtime::profile` when that module's duplicate lock was
        // deleted; the behaviour it guards is unchanged.
        let (_root, _g) = scratch("distinct");
        let a = acquire("main").unwrap();
        let b = acquire("alt").unwrap();
        assert_ne!(a.profile_dir(), b.profile_dir());
    }

    #[test]
    fn force_stop_refuses_a_process_it_did_not_start() {
        // Same guard as `ask_to_stop`, and worth its own test here rather than
        // trusting that the check was only copied correctly: `force_stop` is
        // the sharper signal, so a slip in this one does more damage.
        let holder =
            Holder { pid: 649889, command: "/usr/bin/grep -r something".into(), running_for: None, prefix: None };
        let err = holder.force_stop().expect_err("a stranger's process must be refused");
        assert!(err.contains("not a Cordial client"), "{err}");
    }

    #[test]
    fn cpu_ticks_reads_a_real_processs_scheduled_time() {
        // `sleep` barely runs, but it does get scheduled at least once to be
        // exec'd at all, so this only has to show the parse succeeds against a
        // real `/proc/<pid>/stat` line rather than assert a particular value.
        let mut child = std::process::Command::new("sleep").arg("2").spawn().expect("sleep is on PATH");
        let holder = Holder { pid: child.id(), command: "sleep".into(), running_for: None, prefix: None };
        assert!(holder.cpu_ticks().is_some(), "a running process must have readable /proc/<pid>/stat");
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn cpu_ticks_is_none_for_a_pid_that_does_not_exist() {
        // The escalation logic in `window.rs` samples this across a wait and
        // has to treat "the process is gone" and "the process used no CPU" as
        // different things, so the missing case has to actually be `None`
        // rather than, say, `Some(0)`.
        let holder = Holder { pid: 0, command: String::new(), running_for: None, prefix: None };
        // pid 0 is never a real process from userspace's point of view, and
        // /proc/0 does not exist.
        assert!(holder.cpu_ticks().is_none());
    }

    #[test]
    fn wchan_names_where_a_sleeping_process_is_blocked() {
        // Best-effort, per the doc comment: some kernels refuse this. When it
        // answers at all the two placeholder values ("0", empty) must read as
        // `None` rather than as a wait channel literally named that, because a
        // caller reporting "blocked in 0" would be inventing a diagnosis, not
        // reading one.
        let mut child = std::process::Command::new("sleep").arg("2").spawn().expect("sleep is on PATH");
        std::thread::sleep(std::time::Duration::from_millis(200));
        let holder = Holder { pid: child.id(), command: "sleep".into(), running_for: None, prefix: None };
        if let Some(w) = holder.wchan() {
            assert!(!w.is_empty() && w != "0", "{w}");
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn settings_with(profile: &Path, vr_used: &str) {
        let app = profile.join("data/files/appData");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(
            app.join("GlobalBasicSettings_13.xml"),
            format!("<roblox><Item class=\"UserGameSettings\"><Properties><bool name=\"HasEverUsedVR\">{vr_used}</bool></Properties></Item></roblox>"),
        )
        .unwrap();
        std::fs::create_dir_all(profile.join("run/exe")).unwrap();
    }

    #[test]
    fn the_phone_build_keeps_the_top_level_and_the_quest_build_its_own() {
        let p = Path::new("/x/profiles/main");
        assert_eq!(engine_root(p, Build::Phone), p);
        assert_eq!(engine_root(p, Build::Quest), p.join("quest"));
        // The login is keyed by the profile directory, which neither build
        // changes, so both find the same saved session.
        assert_eq!(engine_data_dir(&engine_root(p, Build::Phone)), p.join("data"));
    }

    #[test]
    fn a_phone_profile_is_never_moved() {
        let (root, _g) = scratch("quest-migrate-phone");
        let profile = root.join("phone");
        settings_with(&profile, "false");
        assert!(!migrate_quest_storage(&profile).unwrap());
        assert!(profile.join("data/files/appData/GlobalBasicSettings_13.xml").is_file());
        assert!(profile.join("run/exe").is_dir());
        assert!(!profile.join(QUEST_STORAGE).exists(), "a phone profile gained a quest/ directory");

        // Nor one with no settings at all: no evidence, no move.
        let bare = root.join("bare");
        std::fs::create_dir_all(bare.join("data/files")).unwrap();
        assert!(!migrate_quest_storage(&bare).unwrap());
        assert!(bare.join("data/files").is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quest_storage_from_before_the_split_moves_once_and_never_clobbers() {
        let (root, _g) = scratch("quest-migrate-quest");
        let profile = root.join("vr");
        settings_with(&profile, "true");
        std::fs::write(profile.join("flags.json"), "{}").unwrap();
        assert!(migrate_quest_storage(&profile).unwrap());
        let quest = engine_root(&profile, Build::Quest);
        assert!(quest.join("data/files/appData/GlobalBasicSettings_13.xml").is_file());
        assert!(quest.join("run/exe").is_dir());
        assert!(!profile.join("data").exists() && !profile.join("run").exists());
        assert!(profile.join("flags.json").is_file(), "account state stays at the profile level");

        // Idempotent: a second call does nothing, and a phone build's fresh
        // data/ written since is not taken for Quest storage.
        settings_with(&profile, "true");
        assert!(!migrate_quest_storage(&profile).unwrap());
        assert!(profile.join("data").is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The warning is for an older build only: the same one and a newer one
    /// are ordinary, and a profile that has recorded nothing has nothing to
    /// warn about.
    #[test]
    fn a_downgrade_warns_and_nothing_else_does() {
        let warned = downgrade_warning(Some("2.738.0.1397"), "2.736.0.1408").expect("older warns");
        assert!(warned.contains("last ran Roblox 2.738.0.1397"), "{warned}");
        assert!(warned.contains("Stored data"), "{warned}");
        assert!(warned.contains("has not measured"), "it must not claim a harm nobody measured: {warned}");
        assert_eq!(downgrade_warning(Some("2.738.0.1397"), "2.738.0.1397"), None, "the same build");
        assert_eq!(downgrade_warning(Some("2.736.0.1408"), "2.738.0.1397"), None, "a newer build");
        assert_eq!(downgrade_warning(None, "2.700.0.1"), None, "nothing recorded");
        // Numeric, not textual: 2.99 is older than 2.738.
        assert!(downgrade_warning(Some("2.738.0.1"), "2.99.0.1").is_some());
    }

    #[test]
    fn the_last_build_round_trips_and_a_hand_edited_value_is_ignored() {
        let (dir, _guard) = scratch("last-build");
        assert_eq!(last_roblox_version(&dir), None);
        record_last_roblox_version(&dir, "2.738.0.1397").unwrap();
        assert_eq!(last_roblox_version(&dir).as_deref(), Some("2.738.0.1397"));
        assert!(record_last_roblox_version(&dir, "../etc").is_err());
        std::fs::write(dir.join(LAST_BUILD), "../../etc/passwd").unwrap();
        assert_eq!(last_roblox_version(&dir), None);
    }

    #[test]
    fn clearing_stored_data_takes_every_builds_data_and_nothing_else() {
        let (root, _g) = scratch("clear");
        let profile = root.join("p");
        for d in ["data/files", "data.clearing", "quest/data", "quest/run", "rosemary/prefix/drive", "rosemary/other"] {
            std::fs::create_dir_all(profile.join(d)).unwrap();
        }
        std::fs::write(profile.join("data/files/a"), [0; 100]).unwrap();
        std::fs::write(profile.join("quest/data/v"), [0; 3]).unwrap();
        std::fs::write(profile.join("rosemary/prefix/drive/b"), [0; 20]).unwrap();
        // What an interrupted clear leaves behind. It must not block this one.
        std::fs::write(profile.join("data.clearing/old"), "x").unwrap();
        for kept in ["cookies", "flags.json", "quest/run/r", "rosemary/other/c"] {
            std::fs::write(profile.join(kept), "keep").unwrap();
        }

        assert_eq!(clear_engine_data("p"), Ok(123));

        for gone in ["data", "data.clearing", "quest/data", "rosemary/prefix", "rosemary-prefix.clearing"] {
            assert!(!profile.join(gone).exists(), "{gone} must be gone");
        }
        for kept in ["cookies", "flags.json", "quest/run/r", "rosemary/other/c"] {
            assert_eq!(std::fs::read_to_string(profile.join(kept)).unwrap(), "keep", "{kept}");
        }
        assert_eq!(clear_engine_data("new"), Ok(0), "nothing stored is not a failure");
    }

    #[test]
    fn stored_data_is_not_cleared_under_a_client_that_has_the_profile() {
        let (root, _g) = scratch("clear-held");
        std::fs::create_dir_all(root.join("p/data")).unwrap();
        let _client = acquire("p").unwrap();
        assert!(clear_engine_data("p").unwrap_err().contains("already open"));
        assert!(root.join("p/data").exists());
    }

    /// The button says "this profile's data". A prefix shared through
    /// `ROSEMARY_PREFIX`, or a `data` somebody linked to another disk, is not
    /// this profile's to delete.
    #[test]
    fn clearing_stored_data_never_reaches_outside_the_profile() {
        let (root, _g) = scratch("clear-outside");
        let (profile, shared, disk) = (root.join("p"), root.join("shared"), root.join("disk"));
        for d in [&profile, &shared, &disk] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(shared.join("system.reg"), "theirs").unwrap();
        std::fs::write(disk.join("file"), "theirs").unwrap();
        std::os::unix::fs::symlink(&disk, profile.join("data")).unwrap();

        let previous = std::env::var_os("ROSEMARY_PREFIX");
        std::env::set_var("ROSEMARY_PREFIX", &shared);
        let cleared = clear_engine_data("p");
        match previous {
            Some(v) => std::env::set_var("ROSEMARY_PREFIX", v),
            None => std::env::remove_var("ROSEMARY_PREFIX"),
        }

        cleared.unwrap();
        assert!(!profile.join("data").exists(), "the link itself goes");
        assert!(shared.join("system.reg").is_file(), "a shared prefix is not this profile's");
        assert!(disk.join("file").is_file(), "what the link pointed at stays");
    }

    #[test]
    fn a_legacy_profile_is_moved_whole_and_made_private() {
        let (root, _g) = scratch("legacy");
        let (legacy, target) = (root.join("instances/default"), root.join("profiles/default"));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("cookies"), "session").unwrap();
        std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(move_legacy(&legacy, target.clone(), || true), None, "not underneath a running client");
        assert!(legacy.join("cookies").is_file() && !target.exists());

        assert_eq!(move_legacy(&legacy, target.clone(), || false), Some(target.clone()));
        assert!(!legacy.exists());
        assert_eq!(std::fs::read_to_string(target.join("cookies")).unwrap(), "session");
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "the old umask must not follow the session in");

        assert_eq!(move_legacy(&legacy, target, || false), None, "a second launch has nothing to do");
    }

    #[test]
    fn a_legacy_profile_never_replaces_one_already_in_use() {
        let (root, _g) = scratch("legacy-both");
        let (legacy, target) = (root.join("instances/default"), root.join("profiles/default"));
        // Empty, which is the case a bare `rename` would overwrite.
        for d in [&legacy, &target] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(legacy.join("cookies"), "old").unwrap();

        assert_eq!(move_legacy(&legacy, target.clone(), || false), None);
        assert!(legacy.join("cookies").is_file(), "the old one is left where it was");
        assert!(!target.join("cookies").exists());
    }
}
