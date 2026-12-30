//! Profiles, and the claim an instance takes on one.
//!
//! [ADR-012](../../../docs/adr/ADR-012-profiles-and-instances.md): an *instance*
//! is a running process, a *profile* is the directory holding one account's
//! Roblox storage, and at most one instance holds a profile at a time, because
//! two writers corrupt it.
//!
//! This is the only implementation of that lock, for the launcher and the client
//! alike: do not write a second copy. A launcher calls [`acquire`] then
//! [`Claim::hand_to`], so the *instance* holds the claim. A client calls
//! [`claim_for_instance`], which adopts the handed-down descriptor or takes its
//! own lock; re-locking unconditionally would refuse itself.

use std::ffi::c_int;
use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};

unsafe extern "C" {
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

/// `F_GETFD` and `F_SETFD` from `fcntl.h`. Setting the flags to 0 clears
/// `FD_CLOEXEC`.
const F_GETFD: c_int = 1;
const F_SETFD: c_int = 2;

/// Put back on the handed-down descriptor once the client has adopted it (see
/// [`claim_for_instance`]). [`Claim::hand_to`] clears it to cross one `exec`;
/// left clear it crosses every later one, and a `bwrap` plugin sandbox outliving
/// the client would keep the profile busy.
const FD_CLOEXEC: c_int = 1;

/// Names, in the child's environment, the descriptor [`Claim::hand_to`] passed
/// down. A client cannot tell an inherited lock from no lock by looking at its
/// descriptor table, and [`claim_for_instance`] checks the answer against
/// `/proc/self/fd` rather than believing it.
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

/// A profile name that cannot escape the profile root. Names are typed by the
/// user, so `../` and absolute paths are refused rather than sanitised:
/// rewriting one would open a profile other than the one chosen.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn dir(name: &str) -> Result<PathBuf, String> {
    dir_in(&root(), name)
}

fn dir_in(root: &Path, name: &str) -> Result<PathBuf, String> {
    if !is_valid_name(name) {
        return Err(format!("{name:?} is not a usable profile name; use letters, digits, - and _"));
    }
    Ok(root.join(name))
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

/// An instance's claim on a profile. The lock lasts as long as the file is open:
/// `flock` belongs to the open file description, so closing every handle
/// releases it, and a child that inherits one keeps it (see [`Claim::hand_to`]).
#[derive(Debug)]
pub struct Claim {
    file: File,
    dir: PathBuf,
}

impl Claim {
    pub fn profile_dir(&self) -> &Path {
        &self.dir
    }

    /// Give this claim to a process about to be spawned, so the *instance* holds
    /// it and keeps it when the launcher quits. `fork` shares the open file
    /// description a `flock` belongs to and `exec` keeps it, but Rust sets
    /// `FD_CLOEXEC` on every `File`, so the child clears it before `exec`. If
    /// that fails the spawn fails rather than launching unprotected.
    ///
    /// [`HANDED_LOCK`] is set here so the marker and the descriptor cannot come
    /// apart.
    pub fn hand_to(&self, command: &mut std::process::Command) {
        let fd = self.file.as_raw_fd();
        command.env(HANDED_LOCK, fd.to_string());
        // SAFETY: the closure runs between fork and exec, where it must be
        // async-signal-safe, which `fcntl` is. The fork copied `fd`, and the
        // caller keeps the claim open until `spawn` returns.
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

/// Descriptors this process was started with beyond the standard three, the
/// launcher's profile and build locks among them.
#[derive(Debug)]
pub struct Handed(Vec<c_int>);

impl Handed {
    /// For a process between the launcher and the game (`cordial-session`): from
    /// now on nothing it starts gets these, except what [`Self::pass_to`] is
    /// given, or a plugin left running would keep the profile busy. Call it
    /// before starting anything.
    pub fn keep() -> Handed {
        let listed: Vec<c_int> = std::fs::read_dir("/proc/self/fd")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect();
        // What this process opened for itself already has the flag, and so is
        // left out. SAFETY: both commands are safe for any number, a closed one
        // returning EBADF.
        let handed: Vec<c_int> =
            listed.into_iter().filter(|&fd| fd > 2 && unsafe { fcntl(fd, F_GETFD) } == 0).collect();
        for &fd in &handed {
            // SAFETY: as above.
            unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) };
        }
        Handed(handed)
    }

    /// Leave them open in the process `command` starts.
    pub fn pass_to(&self, command: &mut std::process::Command) {
        let fds = self.0.clone();
        // SAFETY: the closure only calls `fcntl`, which is async-signal-safe,
        // and these descriptors stay open for as long as this process runs.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(command, move || {
                for &fd in &fds {
                    if fcntl(fd, F_SETFD, 0 as c_int) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
}

/// Take a claim on `name`, creating the profile if it is new, and fail at once
/// if another instance holds it. The lock is advisory: it stops Cordial opening
/// a profile twice by accident, not a process that never asks.
pub fn acquire(name: &str) -> Result<Claim, Error> {
    acquire_in(&root(), name)
}

/// [`acquire`] with the profiles somewhere other than [`root`].
pub fn acquire_in(root: &Path, name: &str) -> Result<Claim, Error> {
    let dir = dir_in(root, name).map_err(Error::Unusable)?;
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

/// Whether a live process holds `name`'s profile. The `.lock` file's existence
/// proves nothing, since nothing deletes it, so this asks the kernel with
/// [`acquire`]'s `LOCK_EX_NB`. A free profile is locked for the instant until
/// `file` drops, so an `acquire` racing this can be refused; a holder is not
/// disturbed. `false` for a profile never launched.
pub fn is_held(name: &str) -> bool {
    let Ok(dir) = dir(name) else { return false };
    let Ok(file) = File::open(dir.join(".lock")) else { return false };
    // SAFETY: `file` is open for the duration of this call. Read-only access
    // is enough — `flock` locks the open file description, not a particular
    // access mode.
    unsafe { flock(file.as_raw_fd(), LOCK_EX_NB) != 0 }
}

/// Whether some profile other than `exclude` has a live holder, so that
/// launching `exclude` would be multi-instancing: a Roblox account risk, not a
/// storage one (`multi_instance_warning.rs`). `exclude` itself is skipped
/// because [`acquire`] already refuses a second launch of it.
pub fn other_profile_is_running(exclude: &str) -> bool {
    list().iter().filter(|name| name.as_str() != exclude).any(|name| is_held(name))
}

/// The claim a *client* holds on the profile it runs: adopted from the launcher
/// if [`HANDED_LOCK`] names it, taken here otherwise (`cordial-run` by hand).
///
/// [`acquire`] alone is wrong for a client: a second `open` of the lock file
/// conflicts with the `flock` on the first even within one process, so a
/// launched client would be refused its own profile. Adoption checks the
/// descriptor against `/proc/self/fd`, so a stray variable cannot make a client
/// claim a lock it does not hold, re-asserts the `flock` and puts `FD_CLOEXEC`
/// back.
pub fn claim_for_instance(name: &str) -> Result<Claim, Error> {
    let dir = dir(name).map_err(Error::Unusable)?;
    match adopt_handed_lock(&dir) {
        Some(file) => Ok(Claim { file, dir }),
        None => acquire(name),
    }
}

/// The descriptor a launcher handed down, if it checks out. `None` means "take
/// your own lock", never "you already hold one": the caller falls back to
/// [`acquire`], so a lock nobody took is never reported.
fn adopt_handed_lock(dir: &Path) -> Option<File> {
    let raw = std::env::var(HANDED_LOCK).ok()?;
    // Consumed rather than read. The client execs plugin sandboxes, and a
    // descriptor number is meaningless in a process that did not inherit it —
    // worse, it could name something else entirely by then.
    // SAFETY: the client claims its profile before it starts a thread.
    unsafe { std::env::remove_var(HANDED_LOCK) };

    let fd: c_int = raw.trim().parse().ok().filter(|fd| *fd >= 0)?;
    let expected = std::fs::canonicalize(dir.join(".lock")).ok()?;
    let actual = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
    if actual.as_deref() != Some(expected.as_path()) {
        // Loud, because launcher and client disagree about which profile is
        // running. Taking our own lock is safe: if the handed descriptor does
        // hold this one, we are refused by it and say so.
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
        // Reached only if another open file description holds the lock, so this
        // descriptor is not the one that took it. The launcher's path cannot
        // produce that; the fallback asks the kernel again.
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

    // SAFETY: ownership transfers here. The descriptor arrived across an `exec`,
    // so no other `File` wraps it, and the lock now lasts as long as the
    // returned `Claim`.
    Some(unsafe { File::from_raw_fd(fd) })
}

/// The process holding a profile's lock, so a refusal can name something to act
/// on: there is often no window to find.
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
    /// had its chance (`window.rs` escalates): the engine gets none to finish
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

/// Which process has `path` open, if it can be told. Not from `/proc/locks`,
/// which names whoever took the lock: after [`Claim::hand_to`] that is a
/// launcher that has usually exited. The lock follows the open file, so
/// `/proc/*/fd` is scanned for it.
///
/// Best effort: processes of other users or mount namespaces are not matched, so
/// `None` means "could not tell", never "nobody holds it".
fn holder_of(path: &Path) -> Option<Holder> {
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
            let running_for =
                std::fs::metadata(entry.path()).and_then(|m| m.modified()).ok().and_then(|start| start.elapsed().ok());
            let mut holder = Holder { pid, command, running_for, prefix: None };
            holder.prefix = holder.rosemary_prefix();
            return Some(holder);
        }
    }
    None
}

/// Why a profile could not be claimed. `Busy` is the lock working rather than a
/// fault, and the interface owes it an offer of another profile, so a caller
/// must not have to match on message text to tell them apart.
#[derive(Debug)]
pub enum Error {
    /// The profile, and whichever process holds it if that could be determined.
    Busy(String, Option<Holder>),
    Unusable(String),
}

impl Error {
    /// What to print under a refusal in a terminal. Separate from `Display`
    /// because a dialog shows the same error with its own buttons. Long on
    /// purpose: it has to say that this is not a crash, why, and how to get
    /// round it.
    pub fn advice(&self) -> Option<&'static str> {
        match self {
            Error::Busy(..) => Some(
                "A profile is one account's Roblox storage, and two clients writing one \
                 storage directory corrupt it (ADR-012). This is a refusal, not a crash.\n\n\
                 To run a second client alongside the first, give it a profile of its own:\n\
                 \n    cordial-run --profile <another-name> ...\n\n\
                 or a whole data root of its own, which is what this repository asks agents \
                 and test runs to do:\n\
                 \n    XDG_DATA_HOME=~/.cache/cordial-<yours>/data \\\n    \
                 XDG_CACHE_HOME=~/.cache/cordial-<yours>/cache \\\n    \
                 XDG_CONFIG_HOME=~/.cache/cordial-<yours>/config cordial-run ...\n\n\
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

/// The engine's own directory, `<profile>/data`. Mostly cache, but it also holds
/// the engine's `LocalStorage`, `rbx-storage.db` and `ClientSettings`, so a
/// control that deletes it must say so. The sign-in and Cordial's own
/// per-profile files are not in it.
///
/// Removing all of it has cleared the signed-in startup freeze; which part
/// matters is unknown (`docs/analysis/startup-freeze-capture.md`).
pub fn engine_data_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join("data")
}

/// What "stored data" means for a profile (the phone build's, the Quest build's
/// and Cordial (rosemary)'s prefix), each with the name it is moved aside to
/// while it is deleted.
///
/// Always the profile's own prefix, never `ROSEMARY_PREFIX`, which can point at
/// one shared with something else and is not ours to delete. Clearing the prefix
/// drops the client's cookies; the saved sign-in is in the secret store and is
/// handed over again at the next launch.
fn stored_data(profile_dir: &Path) -> [(PathBuf, &'static str); 3] {
    [
        (engine_data_dir(profile_dir), "data.clearing"),
        (engine_data_dir(&engine_root(profile_dir, Build::Quest)), "quest-data.clearing"),
        (profile_dir.join("rosemary").join("prefix"), "rosemary-prefix.clearing"),
    ]
}

/// Bytes of [`stored_data`], counting what cannot be read as nothing: this only
/// puts a number on a button.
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

/// Delete a profile's [`stored_data`], returning what it freed. Holds the
/// profile's claim throughout, since a client can start while the question is
/// still on screen. Each directory is renamed aside and then deleted, because a
/// half-removed `data/` leaves the engine some of its files and not others.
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
/// the two share what belongs to the account (the lock, the saved sign-in keyed
/// by this directory's path, flags, plugin grants) and keep apart the engine's
/// `data/` and `run/`, because they are different engine versions that read the
/// same settings differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Build {
    Phone,
    Quest,
}

/// The subdirectory holding the Quest build's engine storage.
pub const QUEST_STORAGE: &str = "quest";

/// Where `build`'s engine storage hangs off `profile_dir`. The phone build keeps
/// the top level, so nothing in an existing profile moves and only a profile
/// used for VR gains `quest/`.
pub fn engine_root(profile_dir: &Path, build: Build) -> PathBuf {
    match build {
        Build::Phone => profile_dir.to_path_buf(),
        Build::Quest => profile_dir.join(QUEST_STORAGE),
    }
}

/// Move Quest storage written before [`Build`] existed into `quest/`, once
/// (ADR-053).
///
/// Only when `GlobalBasicSettings_13.xml` records `HasEverUsedVR` as true.
/// **INFERRED:** that no phone build ever writes that. Never when `quest/`
/// exists, so Quest storage used since is not clobbered. The caller holds the
/// profile lock and has not yet opened engine storage.
pub fn migrate_quest_storage(profile_dir: &Path) -> std::io::Result<bool> {
    let quest = engine_root(profile_dir, Build::Quest);
    if quest.exists() || !written_by_quest_build(profile_dir) {
        return Ok(false);
    }
    std::fs::create_dir_all(&quest)?;
    let mut moved = Vec::new();
    for name in ["data", "run"] {
        let from = profile_dir.join(name);
        if !from.exists() {
            continue;
        }
        if let Err(e) = std::fs::rename(&from, quest.join(name)) {
            // Put back, or half of it stays where the phone build finds it.
            for name in moved {
                let _ = std::fs::rename(quest.join(name), profile_dir.join(name));
            }
            let _ = std::fs::remove_dir(&quest);
            return Err(e);
        }
        moved.push(name);
    }
    Ok(true)
}

fn written_by_quest_build(profile_dir: &Path) -> bool {
    let settings = engine_data_dir(profile_dir).join("files/appData/GlobalBasicSettings_13.xml");
    let Ok(text) = std::fs::read_to_string(settings) else { return false };
    // `<bool name="HasEverUsedVR">true</bool>`, the engine's own shape.
    text.split("name=\"HasEverUsedVR\">").nth(1).is_some_and(|rest| rest.starts_with("true<"))
}

/// The file holding the version this profile is pinned to, per-profile
/// configuration like `flags.json`
/// ([ADR-013](../../../docs/adr/ADR-013-per-profile-configuration.md)).
pub const PIN: &str = "roblox-version";

/// The Roblox version this profile is pinned to. `None`, the ordinary case,
/// follows the current build.
pub fn pinned_version(profile_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(profile_dir.join(PIN)).ok()?;
    let trimmed = text.trim().to_string();
    // Validated on the way out too: the file can be edited by hand, and the
    // version is joined onto a path.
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

/// The file holding the build this profile's client was last started on, so that
/// moving it to an older one can be noticed
/// ([ADR-054](../../../docs/adr/ADR-054-cordial-owns-its-roblox-builds.md)).
/// Such a move does not touch or snapshot `data/`.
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

/// What to say when a profile that last ran `last` is about to run `target`.
/// Only an older build gets a warning.
///
/// **INFERRED** that an older build may not understand what a newer one saved:
/// nothing measured says a downgrade corrupts anything (ADR-053 compared phone
/// and Quest builds only), so the text says what is not known and how to clear
/// the data.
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

/// Every version any profile has pinned, which the store must not prune. All
/// profiles, or an update in one would remove the build another is pinned to and
/// its launch would fail on a missing directory.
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
    /// The sign-in is gone and something else could not be deleted.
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
/// window state, play history, kept character and Roblox's data.
///
/// The sign-in is erased first, from the keyring too: entries are keyed by the
/// profile's directory (`secrets::attributes`), so a token left behind would be
/// inherited by a later profile at the same path. If a file cannot be destroyed,
/// nothing is deleted. A keyring that cannot be reached, or stops answering,
/// does not stop the deletion: it is reported in [`Removed`], and the next
/// profile of this name starts signed out.
///
/// Refused while the profile is held. The directory is renamed aside before
/// removal, so an interrupted deletion leaves no half-profile under the old
/// name; [`list`] does not offer the leftover and the next removal of that name
/// clears it. The caller chooses the new current profile.
///
/// Adapted from DamnShabu/stacked's `remove_profile` (GPL-3.0-or-later).
pub fn remove(name: &str) -> Result<Removed, RemoveError> {
    let pick = || match crate::secrets::usable() {
        Ok(()) => (crate::secrets::Store::Keyring, None),
        Err(why) => (crate::secrets::Store::File, Some(why)),
    };
    remove_with(name, pick, &crate::secrets::service)
}

/// [`remove`] with the choice of secret store and the keyring given by the
/// caller, so it is testable without a session bus.
fn remove_with(
    name: &str,
    pick_store: impl FnOnce() -> (crate::secrets::Store, Option<String>),
    ask: &dyn Fn(crate::secrets::Ask) -> crate::secrets::Answer,
) -> Result<Removed, RemoveError> {
    if !list().iter().any(|n| n == name) {
        return Err(RemoveError::Missing);
    }
    let claim = acquire(name).map_err(RemoveError::Claim)?;
    let dir = claim.profile_dir().to_path_buf();
    let (store, mut keyring_unreached) = pick_store();
    let kinds = crate::secrets::KINDS;
    // The files first and on their own, so that a failure after this is the
    // keyring's.
    for kind in kinds {
        crate::secrets::erase_with(crate::secrets::Store::File, &dir, kind, ask)
            .map_err(|e| RemoveError::Erase(format!("could not erase the saved {}: {e}", kind.name())))?;
    }
    if store == crate::secrets::Store::Keyring {
        keyring_unreached = kinds
            .iter()
            .try_for_each(|&kind| crate::secrets::erase_with(store, &dir, kind, ask))
            .map_err(|e| e.to_string())
            // Keyed by the path too.
            .and_then(|()| crate::secrets::erase_engine_values(&dir, ask))
            .err();
    }
    if keyring_unreached.is_some() {
        for kind in kinds {
            crate::secrets::owe_sign_out(&dir, kind)
                .map_err(|e| RemoveError::Delete(format!("could not record the sign-out: {e}")))?;
        }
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

/// A size for a sentence: powers of ten and one decimal place.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GB", 1_000_000_000), ("MB", 1_000_000), ("kB", 1_000)];
    for (unit, scale) in UNITS {
        if bytes >= scale {
            return format!("{:.1} {unit}", bytes as f64 / scale as f64);
        }
    }
    format!("{bytes} bytes")
}

/// Move a pre-ADR-012 layout (`cordial/instances/default`) into place, once, or
/// the first launch starts empty and presents as signed out. Never over an
/// existing profile, even an empty one, which a bare `rename` would replace.
/// Deferred while a client runs: the old layout was never locked, so this could
/// move it from under a live engine.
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
/// `cordial-run` passes its own question: asked here, it would find itself.
pub fn move_legacy(legacy: &Path, target: PathBuf, client_running: fn() -> bool) -> Option<PathBuf> {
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

/// Whether any `cordial-run` is up, asked of `/proc` before moving a directory
/// nothing has locked.
fn a_client_is_running() -> bool {
    a_client_is_running_in(Path::new("/proc"), std::process::id())
}

/// `comm` is the main thread's name, which the engine changes to `Main`, so the
/// executable's name is asked too. `own_pid` is left out: `cordial-run` makes the
/// move itself, and would otherwise always find a client.
fn a_client_is_running_in(proc_root: &Path, own_pid: u32) -> bool {
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return false;
    };
    entries.flatten().any(|e| {
        // Numbers only: `self` would be this process again.
        e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()).is_some_and(|pid| pid != own_pid)
            && (std::fs::read_to_string(e.path().join("comm")).is_ok_and(|comm| comm.trim() == "cordial-run")
                || std::fs::read_link(e.path().join("exe")).is_ok_and(|exe| is_client_binary(&exe)))
    })
}

/// A binary replaced by an upgrade reads ` (deleted)`, and Nix's wrapper runs
/// the real one as `.cordial-run-wrapped`.
fn is_client_binary(exe: &Path) -> bool {
    exe.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
        matches!(name.strip_suffix(" (deleted)").unwrap_or(name), "cordial-run" | ".cordial-run-wrapped")
    })
}

/// Make a profile directory readable only by its owner. It can hold a live
/// session (the `cookies` file where there is no Secret Service), and
/// `create_dir_all` applies the umask, usually `0755`, which lets any other
/// account read it (ADR-012). Best effort: a filesystem without Unix permissions
/// is no reason not to launch.
pub fn restrict_to_owner(path: &Path) {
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

    /// `CORDIAL_PROFILE_ROOT` is process-wide and tests share a process, so each
    /// holds [`crate::spawning`], which also keeps another test's child from
    /// holding a claim these tests expect to be free.
    fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let guard = crate::spawning();
        let p = crate::scratch(tag);
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("CORDIAL_PROFILE_ROOT", &p) };
        // Beside it, since everything inside is a profile. Deleting one deletes
        // from the cache too, and that must not be the user's own.
        let cache = p.with_extension("cache");
        let _ = std::fs::remove_dir_all(&cache);
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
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

    /// The file store's deletion, which must not ask the keyring anything.
    fn silent(_: crate::secrets::Ask) -> crate::secrets::Answer {
        unreachable!("the file store must not touch the keyring")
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

        assert_eq!(remove_with("gone", file_store, &silent).unwrap(), Removed::default());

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
        assert!(matches!(remove_with("live", file_store, &silent), Err(RemoveError::Claim(Error::Busy(..)))));
        assert!(dir("live").unwrap().join("cookies").is_file(), "a refused deletion must delete nothing");
        drop(running);
    }

    #[test]
    fn a_profile_that_does_not_exist_is_missing_and_is_not_created() {
        let (_root, _g) = scratch("remove-missing");
        assert!(matches!(remove_with("nothing", file_store, &silent), Err(RemoveError::Missing)));
        assert!(list().is_empty(), "asking to delete must not create it");
    }

    /// A previous deletion that died between the rename and the removal.
    #[test]
    fn an_interrupted_deletion_does_not_block_the_next() {
        let (root, _g) = scratch("remove-leftover");
        create("again");
        std::fs::create_dir_all(root.join(".again.removing/data")).unwrap();
        remove_with("again", file_store, &silent).unwrap();
        assert!(!root.join(".again.removing").exists());
        assert!(!list().contains(&"again".to_string()));
    }

    /// The item is keyed by the path, so a new profile of the same name is
    /// asking the keyring for the deleted one's.
    #[test]
    fn a_profile_deleted_with_the_keyring_locked_does_not_hand_its_login_on() {
        use crate::secrets::{Ask, Store};
        let (_root, _g) = scratch("remove-locked");
        create("again");
        let locked = || (Store::File, Some("locked".to_string()));
        assert!(remove_with("again", locked, &silent).unwrap().keyring_unreached.is_some());
        create("again");
        let dir = dir("again").unwrap();

        // The next launch, unlocked, with the old items still there.
        let removed = std::cell::Cell::new(0);
        let keyring = |request| match request {
            Ask::Read(_) => Ok(Some("the old login".to_string())),
            Ask::Remove(_) => {
                removed.set(removed.get() + 1);
                Ok(None)
            }
            _ => Ok(None),
        };
        for kind in crate::secrets::KINDS {
            assert_eq!(crate::secrets::load_with(Store::Keyring, &dir, kind, &keyring), None);
        }
        assert_eq!(removed.get(), 3, "and the items go");
        assert!(crate::secrets::KINDS.iter().all(|kind| !dir.join(kind.name()).exists()));
    }

    #[test]
    fn a_keyring_that_stops_answering_does_not_stop_the_deletion() {
        use crate::secrets::{Ask, Kind, Store};
        let (_root, _g) = scratch("remove-wedged");
        create("gone");
        let dir = dir("gone").unwrap();
        let answering = || (Store::Keyring, None);
        let removed = remove_with("gone", answering, &|_| Err("it did not answer".to_string())).unwrap();
        assert_eq!(removed.keyring_unreached.as_deref(), Some("it did not answer"));
        assert!(!dir.exists());

        // And the sign-out is owed to the next profile of that name.
        create("gone");
        let old = |request| match request {
            Ask::Read(_) => Ok(Some("the old login".to_string())),
            _ => Ok(None),
        };
        assert_eq!(crate::secrets::load_with(Store::Keyring, &dir, Kind::Identity, &old), None);
    }

    #[test]
    fn a_file_that_cannot_be_destroyed_still_stops_the_deletion() {
        let (_root, _g) = scratch("remove-stuck");
        create("stuck");
        // A directory where the file goes, which cannot be overwritten.
        let dir = dir("stuck").unwrap();
        std::fs::create_dir(dir.join("cookies")).unwrap();
        let answering = || (crate::secrets::Store::Keyring, None);
        let removed = remove_with("stuck", answering, &|_| Ok(None));
        assert!(matches!(removed, Err(RemoveError::Erase(_))));
        assert!(dir.exists());
    }

    #[test]
    fn deleting_a_profile_takes_its_engine_values_and_no_other_profiles() {
        use crate::secrets::{Ask, Store, LOCAL_STORAGE_SCHEMA};
        let (_root, _g) = scratch("remove-values");
        // One path begins with the whole of the other.
        create("p");
        create("p2");
        let value = |name: &str| {
            std::collections::HashMap::from([
                ("xdg:schema".to_string(), LOCAL_STORAGE_SCHEMA.to_string()),
                ("application".to_string(), "cordial".to_string()),
                ("profile".to_string(), dir(name).unwrap().display().to_string()),
                ("user".to_string(), "1".to_string()),
                ("key".to_string(), "K".to_string()),
            ])
        };
        let items = std::cell::RefCell::new(vec![value("p"), value("p2")]);
        // A search matches items that have every attribute asked for, exactly.
        let keyring = |request| {
            if let Ask::Remove(wanted) = request {
                items.borrow_mut().retain(|item| !wanted.iter().all(|(k, v)| item.get(k) == Some(v)));
            }
            Ok(None)
        };
        let removed = remove_with("p", || (Store::Keyring, None), &keyring).unwrap();
        assert_eq!(removed, Removed::default());
        assert_eq!(*items.borrow(), [value("p2")]);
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
        // The launcher often exits while its client runs, and the lock must not
        // go with it. `sleep` stands in for cordial-run, since the descriptor is
        // what is under test.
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
        // The PID is the recovery path for somebody with no window to close, so
        // it must be the process holding the descriptor, not the one that took
        // the lock (here, the launcher).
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

        // `sleep` is not a client, so Cordial must neither offer to close it nor
        // do so if asked.
        assert!(!holder.is_cordial());
        assert!(holder.ask_to_stop().is_err(), "Cordial must refuse to signal a process it did not start");

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn the_claim_is_released_when_that_instance_exits() {
        // The kernel releases the lock on exit, but only if nothing else holds
        // the descriptor.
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
    /// through [`claim_for_instance`]. It has to be a real process, because a
    /// descriptor crossing an `exec` cannot be modelled in-process, so the test
    /// binary re-executes itself and selects this one. Ignored so `cargo test`
    /// skips it, and it returns at once without the environment that drives it.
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
        // A client that called `acquire` unconditionally would be refused by the
        // lock it inherited, on every shell launch.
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

    /// Between the launcher and the game, the game must hold the profile and a
    /// plugin started beside it must not.
    #[test]
    fn a_handed_lock_goes_to_the_game_and_to_nothing_else_started() {
        let (_root, _g) = scratch("between");
        let claim = acquire("default").unwrap();
        // As it arrives after `hand_to` and an `exec`.
        // SAFETY: `F_SETFD` on a descriptor this test holds open.
        unsafe { fcntl(claim.file.as_raw_fd(), F_SETFD, 0 as c_int) };
        let handed = Handed::keep();

        let sleep = || {
            let mut command = std::process::Command::new("sleep");
            command.arg("30");
            command
        };
        let mut plugin = sleep().spawn().unwrap();
        let mut command = sleep();
        handed.pass_to(&mut command);
        let mut game = command.spawn().unwrap();
        drop(claim);

        let while_playing = acquire("default");
        let _ = game.kill();
        let _ = game.wait();
        let afterwards = acquire("default");
        let _ = plugin.kill();
        let _ = plugin.wait();
        assert!(matches!(while_playing, Err(Error::Busy(..))), "the game must hold the profile");
        assert!(afterwards.is_ok(), "the plugin, still running, kept the profile: {afterwards:?}");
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
        for var in ["XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"] {
            assert!(text.contains(var), "{text}");
        }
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
        // Unless the client puts FD_CLOEXEC back, a plugin sandbox outliving it
        // keeps the profile locked.
        //
        // Handed a lock rather than taking one: a lock the client opened itself
        // is `FD_CLOEXEC` from birth, so that would test nothing.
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
        // A `CORDIAL_PROFILE_LOCK_FD` left in the environment must not make a
        // client announce a lock it does not hold.
        let (_root, _g) = scratch("stale");
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var(HANDED_LOCK, "1") }; // stdout: open, and not the lock.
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
        // Every profile keeps its `.lock` after its holder exits, so a bare file
        // must read as "not held".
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
        // The probe must see a real holder without taking its lock away.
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
        // The profile being launched is `acquire`'s to refuse and must not trip
        // the multi-instance warning; a different live one must.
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
        // Two windows on two profiles is the supported shape and must not block.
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
    fn forcing_a_wrapper_closed_ends_the_game_behind_it_and_not_the_browser() {
        let (root, _g) = scratch("wrapped");
        let dir = root.join("default");
        // Anything with a file called `rosemary` mapped counts as Rosemary.
        let rosemary = root.join("rosemary");
        std::fs::copy("/usr/bin/sleep", &rosemary).unwrap();
        let start = |program: &Path| {
            let mut command = std::process::Command::new(program);
            command.arg("30").env("ROSEMARY_PREFIX", dir.join("rosemary").join("prefix"));
            command.spawn().unwrap()
        };
        let (mut game, mut browser) = (start(&rosemary), start(Path::new("sleep")));
        let mut wrapper = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let command = format!("cordial-session --profile-dir {} --runtime-id x", dir.display());
        let holder = Holder { pid: wrapper.id(), command, running_for: None, prefix: None };

        holder.force_stop().unwrap();
        let _ = wrapper.wait();
        let started = std::time::Instant::now();
        while game.try_wait().unwrap().is_none() && started.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let game_ended = game.try_wait().unwrap().is_some();
        let browser_running = browser.try_wait().unwrap().is_none();
        for child in [&mut game, &mut browser] {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(game_ended, "the game outlived the force close");
        assert!(browser_running, "the browser was killed with the game");
    }

    #[test]
    fn cpu_ticks_reads_a_real_processs_scheduled_time() {
        let _spawning = crate::spawning();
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
        // `window.rs` compares two samples, so a process that is gone must be
        // `None`, not one that used no CPU.
        let holder = Holder { pid: 0, command: String::new(), running_for: None, prefix: None };
        // pid 0 is never a real process from userspace's point of view, and
        // /proc/0 does not exist.
        assert!(holder.cpu_ticks().is_none());
    }

    #[test]
    fn wchan_names_where_a_sleeping_process_is_blocked() {
        let _spawning = crate::spawning();
        // Some kernels refuse this. When it does answer, `0` and empty must read
        // as `None`, or a caller reports "blocked in 0".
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

    #[test]
    fn quest_storage_that_cannot_all_move_stays_and_is_tried_again() {
        use std::os::unix::fs::PermissionsExt;
        let (root, _g) = scratch("quest-migrate-half");
        let profile = root.join("vr");
        settings_with(&profile, "true");
        // A folder that may not be written cannot change its parent. Root may anyway.
        let mode = |mode| std::fs::set_permissions(profile.join("run"), std::fs::Permissions::from_mode(mode)).unwrap();
        mode(0o555);
        if migrate_quest_storage(&profile).is_err() {
            assert!(profile.join("data").is_dir() && !engine_root(&profile, Build::Quest).exists());
            mode(0o755);
            assert!(migrate_quest_storage(&profile).unwrap());
        }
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
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("ROSEMARY_PREFIX", &shared) };
        let cleared = clear_engine_data("p");
        match previous {
            // SAFETY: test only, see ADR-036.
            Some(v) => unsafe { std::env::set_var("ROSEMARY_PREFIX", v) },
            // SAFETY: test only, see ADR-036.
            None => unsafe { std::env::remove_var("ROSEMARY_PREFIX") },
        }

        cleared.unwrap();
        assert!(!profile.join("data").exists(), "the link itself goes");
        assert!(shared.join("system.reg").is_file(), "a shared prefix is not this profile's");
        assert!(disk.join("file").is_file(), "what the link pointed at stays");
    }

    #[test]
    fn a_client_is_found_after_the_engine_renames_its_main_thread() {
        let root = crate::scratch("proc");
        let process = |pid: &str, comm: &str, exe: &str| {
            std::fs::create_dir_all(root.join(pid)).unwrap();
            std::fs::write(root.join(pid).join("comm"), format!("{comm}\n")).unwrap();
            let _ = std::fs::remove_file(root.join(pid).join("exe"));
            std::os::unix::fs::symlink(exe, root.join(pid).join("exe")).unwrap();
        };
        let running = || a_client_is_running_in(&root, 7);
        // Itself, under its number and as `self`.
        process("7", "cordial-run", "/usr/bin/cordial-run");
        process("self", "cordial-run", "/usr/bin/cordial-run");
        process("8", "Main", "/usr/bin/cordial-shell");
        assert!(!running());
        for exe in ["/app/bin/cordial-run", "/usr/bin/cordial-run (deleted)", "/nix/bin/.cordial-run-wrapped"] {
            process("9", "Main", exe);
            assert!(running(), "{exe}");
        }
        // And by name alone, when the link cannot say.
        process("9", "cordial-run", "/usr/bin/other");
        assert!(running());
        let _ = std::fs::remove_dir_all(&root);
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
    #[test]
    fn sizes_read_as_a_sentence() {
        assert_eq!(human_bytes(0), "0 bytes");
        assert_eq!(human_bytes(847), "847 bytes");
        assert_eq!(human_bytes(12_400), "12.4 kB");
        assert_eq!(human_bytes(4_200_000), "4.2 MB");
    }
}
