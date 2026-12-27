//! The session, kept across a restart, because the engine will not keep it: it
//! holds cookies in memory only, and on Android the *Java* side persists them
//! (ADR-012). **The cookie is necessary and not sufficient**; [`crate::identity`]
//! is the other half. The store is [`crate::secrets`].
//!
//! Two traps in the engine's contract (`docs/design/sign-in.md` §8), each giving
//! a successful call and a silently empty jar. The cookie natives do nothing
//! before `nativeAppBridgeV2InitWithParams`. And the getter returns Netscape
//! records while the setter wants `name=value` pairs, so [`to_settable`]
//! converts and the store holds the converted form.
//!
//! **Nothing in this module logs a cookie value.** It travels in [`Jar`], whose
//! `Debug` prints a length; `expose()` is the deliberate way to the bytes.
//! Diagnostics report counts and sizes only.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::secrets::{self, Kind, Store};

pub use cordial_linker_sys::game_activity::Jar;

/// What the store is called: a file name under [`Store::File`], and the `store`
/// attribute under [`Store::Keyring`]. No extension: it is not a document
/// anybody should open, and `.txt` invites exactly that.
const KIND: Kind = Kind::Cookies;

/// Says what the body is to whoever is looking at it, wherever it ended up.
/// It used to end "Keep this file at 0600", which is advice that only means
/// anything in one of the two places this can now live.
const HEADER: &str = "# cordial cookie store v1 -- a live Roblox session. Treat it as a password.";

/// Domains asked for before anything is observed: the engine only reports
/// *changes*, so without these the first launch after a sign-in would save
/// nothing.
const SEED_HOSTS: [&str; 4] = ["roblox.com", ".roblox.com", "apis.roblox.com", "auth.roblox.com"];

const SETTINGS: &str = "com/roblox/engine/jni/NativeSettingsInterface";

/// `nativeGetCookiesForDomain`, once resolved. An `AtomicUsize` because it is
/// used across threads and a raw pointer is not `Send`.
static PULL: AtomicUsize = AtomicUsize::new(0);

/// `nativeSetMultipleCookies`, kept for [`probe`] running late as well as for
/// startup.
static PUSH: AtomicUsize = AtomicUsize::new(0);

/// Hosts the engine has told us its jar changed for.
static OBSERVED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Set by the engine's callback, cleared by the flush. The callback runs on the
/// engine's HTTP thread inside `Set-Cookie` handling, so it must not read the jar
/// there: that would re-enter the engine on its own thread.
static DIRTY: AtomicBool = AtomicBool::new(false);

/// A jar pulled from the engine and not yet written.
struct Pulled {
    store: Store,
    dir: PathBuf,
    records: Vec<(String, Jar)>,
    reason: String,
    /// [`ERASURES`] from before the pull.
    erasures: usize,
}

/// The newest jar to write. Only taken while holding [`WRITING`], so an older one
/// never lands on top of a newer one.
static PENDING: Mutex<Option<Pulled>> = Mutex::new(None);

/// Held while the store is written or erased.
static WRITING: Mutex<()> = Mutex::new(());

/// How many sign-outs there have been. A jar pulled before one is not written
/// after it: that would sign the user back in.
static ERASURES: AtomicUsize = AtomicUsize::new(0);

/// Whether persistence is on at all. The control for every measurement in this
/// area: same binary, same profile, one thing different.
pub fn enabled() -> bool {
    std::env::var_os("CORDIAL_SKIP_COOKIES").is_none()
}

/// Where the store would live as a file, for the `Store::File` fallback. For
/// anything the user reads, use [`where_kept`].
pub fn path() -> PathBuf {
    crate::profile::active().join(KIND.name())
}

/// Where this instance is actually keeping the session, in words.
pub fn where_kept() -> String {
    secrets::where_kept(secrets::active(), &crate::profile::active(), KIND)
}

/// The sink `native/cookies.cpp` calls with each host whose cookies changed. Does
/// no read here; see `DIRTY`.
///
/// # Safety
///
/// `host`, if non-null, must be a nul-terminated C string valid for the call.
pub unsafe extern "C" fn observe_host(host: *const std::ffi::c_char) {
    if host.is_null() {
        return;
    }
    // SAFETY: the C side passes a nul-terminated buffer that outlives the call.
    let host = unsafe { std::ffi::CStr::from_ptr(host) };
    let Ok(host) = host.to_str() else { return };
    if host.is_empty() {
        return;
    }
    if let Ok(mut set) = OBSERVED.lock() {
        set.insert(host.to_string());
    }
    DIRTY.store(true, Ordering::Release);
}

/// Record the address of `nativeGetCookiesForDomain` so the flush can use it.
///
/// # Safety
///
/// `native` must be the exported `nativeGetCookiesForDomain`, which is a static
/// native taking one `String` and returning one. Calling anything else through
/// this signature is undefined.
pub unsafe fn set_pull(native: *mut std::ffi::c_void) {
    PULL.store(native as usize, Ordering::Release);
}

/// Record the address of `nativeSetMultipleCookies`.
///
/// # Safety
///
/// `native` must be the exported `nativeSetMultipleCookies`, a static native
/// taking two `String`s.
pub unsafe fn set_push(native: *mut std::ffi::c_void) {
    PUSH.store(native as usize, Ordering::Release);
}

/// Turn what the engine hands out into what it will take back.
///
/// `nativeSetMultipleCookies` wants `name=value` pairs. Fed the getter's Netscape
/// records it reports nothing wrong and holds **nothing**:
///
/// ```text
/// #HttpOnly_.roblox.com <TAB> TRUE <TAB> / <TAB> FALSE <TAB> 0 <TAB> NAME <TAB> VALUE
/// ```
///
/// Records are joined by `"; "`, not newlines. Name and value are the last two
/// fields; a record with fewer than seven is skipped.
fn to_settable(jar: &Jar) -> String {
    let mut pairs: Vec<String> = Vec::new();
    for record in jar.expose().split("; ") {
        let fields: Vec<&str> = record.split('\t').collect();
        if fields.len() < 7 {
            continue;
        }
        let name = fields[fields.len() - 2];
        let value = fields[fields.len() - 1];
        if name.is_empty() {
            continue;
        }
        pairs.push(format!("{name}={value}"));
    }
    pairs.join("; ")
}

/// Make a jar survive being one line of a tab-separated file. The engine's jar is
/// full of tabs, and dropping such records would write an empty store and report
/// success.
fn escape(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 8);
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            // An unknown escape is kept verbatim rather than dropped: losing a
            // byte in the middle of a token is the failure this whole module
            // is about.
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Read the store back. Missing, unreadable and malformed all mean "no session
/// saved", which is the honest answer and the one that presents as a normal
/// signed-out launch rather than as a failure to start.
pub fn load(dir: &Path) -> Vec<(String, Jar)> {
    load_from(secrets::active(), dir)
}

/// The same against a named store, so tests need not touch a keyring.
fn load_from(store: Store, dir: &Path) -> Vec<(String, Jar)> {
    let Some(text) = secrets::load(store, dir, KIND) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stale = 0;
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let Some((host, jar)) = line.split_once('\t') else { continue };
        let jar = unescape(jar);
        // Reject a record the engine would not take back: it accepts the old
        // Netscape form and discards it, reporting a restore that holds nothing.
        // Detected by shape, not the header's version, which said v1 while the
        // format changed.
        if jar.contains('\t') || !jar.contains('=') {
            stale += 1;
            continue;
        }
        out.push((host.to_string(), Jar::from_stored(jar)));
    }
    if stale > 0 {
        tracing::warn!(
            target: "cookies",
            "[cookies] discarded {stale} record(s) in an old on-disk format; \
             they would have been accepted by the engine and silently ignored. \
             Signing in again will write the store in the current format."
        );
    }
    out
}

/// Write the store. See [`crate::secrets`] for where it ends up.
fn save_to(store: Store, dir: &Path, records: &[(String, Jar)]) -> std::io::Result<()> {
    let mut body = String::new();
    writeln!(body, "{HEADER}").expect("writing to a String cannot fail");
    for (host, jar) in records {
        // The jar is escaped (see `escape`); the host is not, so a host with a
        // separator is refused rather than mangled.
        if host.contains(['\t', '\n']) {
            continue;
        }
        writeln!(body, "{host}\t{}", escape(jar.expose())).expect("writing to a String cannot fail");
    }
    secrets::save(store, dir, KIND, &body)
}

/// Forget the saved session on a sign-out. The flush does not do it: it writes
/// nothing for an empty jar, and cannot replace the item in a keyring that has
/// locked since launch. Marked dirty, so whatever the engine still holds is
/// written back at the next poll. `signed_in` is whether somebody was.
pub fn erase(dir: &Path, signed_in: bool) -> std::io::Result<()> {
    if !enabled() {
        return Ok(());
    }
    erase_from(secrets::active(), dir, signed_in)
}

fn erase_from(store: Store, dir: &Path, signed_in: bool) -> std::io::Result<()> {
    ERASURES.fetch_add(1, Ordering::AcqRel);
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    // Signed in and out again before the first flush there is no file, which
    // `erase` takes for nothing to sign out of. An empty body is the marker.
    if signed_in && store == Store::File {
        secrets::save(store, dir, KIND, "")?;
    }
    let erased = secrets::erase(store, dir, KIND);
    mark_dirty();
    erased
}

/// Have the jar written at the next poll.
pub fn mark_dirty() {
    DIRTY.store(true, Ordering::Release);
}

/// How often the jar is written even with no change announced. The engine's
/// `onSetCookie` fires on a signed-out start, and the jar is then saved at the
/// next poll, but nobody has watched it fire for a sign-in, so relying on it
/// could lose a session when the client is killed.
const FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Pull and write when something has changed, and periodically regardless.
/// Called every looper poll, so the cheap checks come first.
pub fn flush_if_dirty() {
    if DIRTY.swap(false, Ordering::AcqRel) {
        flush_in_background("changed");
        return;
    }
    // `Mutex<Instant>` rather than an atomic: this runs on the looper thread
    // only, and the lock is uncontended.
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let due = {
        let Ok(mut last) = LAST.lock() else { return };
        let now = std::time::Instant::now();
        match *last {
            Some(t) if now.duration_since(t) < FLUSH_INTERVAL => false,
            _ => {
                *last = Some(now);
                true
            }
        }
    };
    if due {
        flush_in_background("periodic");
    }
}

/// The engine's jar for every host worth asking about, in the form the store
/// holds, and how many hosts the engine had named. `native` is [`PULL`], not 0.
/// Call on the looper thread, never from inside the engine's cookie callback.
fn pull_all(native: usize) -> (Vec<(String, Jar)>, usize) {
    let mut hosts: BTreeSet<String> = SEED_HOSTS.iter().map(|h| h.to_string()).collect();
    let observed = if let Ok(set) = OBSERVED.lock() {
        hosts.extend(set.iter().cloned());
        set.len()
    } else {
        0
    };

    let mut records: Vec<(String, Jar)> = Vec::new();
    for host in hosts {
        // SAFETY: `native as *mut std::ffi::c_void` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe {
            cordial_linker_sys::game_activity::cookies_for_domain(native as *mut std::ffi::c_void, SETTINGS, &host)
        } {
            // Converted on the way out, so a restore is a straight hand-over.
            Ok(jar) if !jar.is_empty() => {
                let settable = to_settable(&jar);
                if !settable.is_empty() {
                    records.push((host, Jar::from_stored(settable)));
                }
            }
            Ok(_) => {}
            // Hosts and sizes are safe to name and are the only way anyone
            // diagnoses a jar that will not round-trip. The value never is.
            Err(e) => tracing::warn!(target: "cookies", "[cookies] {host}: {e}"),
        }
    }
    (records, observed)
}

/// What the engine holds now, or the store at `dir` while it holds nothing. For
/// a web window: with the keyring asked for and locked or missing, nothing is
/// ever saved, and reading the store opened every window signed out and as
/// another device. Same threads as [`pull_all`].
pub fn current(dir: &Path) -> Vec<(String, Jar)> {
    let native = PULL.load(Ordering::Acquire);
    let live = if native == 0 { Vec::new() } else { pull_all(native).0 };
    live_or_stored(live, || load(dir))
}

fn live_or_stored(live: Vec<(String, Jar)>, stored: impl FnOnce() -> Vec<(String, Jar)>) -> Vec<(String, Jar)> {
    if live.is_empty() {
        stored()
    } else {
        live
    }
}

/// Pull the jar here and write it on another thread.
///
/// **A write waits for the disk (`fsync`) or the keyring, either of which can
/// take seconds.** On the looper thread that held the player's keys and mouse
/// (#108).
fn flush_in_background(reason: &str) {
    if let Some(pulled) = pull(reason) {
        write_in_background(pulled);
    }
}

fn write_in_background(pulled: Pulled) {
    // One already waiting has a thread coming for it, which takes this instead.
    if PENDING.lock().unwrap_or_else(|e| e.into_inner()).replace(pulled).is_some() {
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("cordial-session".into()).spawn(write_pending) {
        tracing::warn!(target: "cookies", "[cookies] no thread to save the session on: {e}");
        write_pending();
    }
}

/// Write what is in [`PENDING`], after any write already going on.
fn write_pending() {
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pulled) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let Pulled { store, dir, records, reason, erasures } = pulled;
    if erasures != ERASURES.load(Ordering::Acquire) {
        return;
    }
    match save_to(store, &dir, &records) {
        Ok(()) => {
            let bytes: usize = records.iter().map(|(_, j)| j.len()).sum();
            tracing::debug!(
                target: "cookies",
                "[cookies] {reason}: saved {} domain(s), {bytes} bytes to {}",
                records.len(),
                secrets::where_kept(store, &dir, KIND)
            );
        }
        // Warned every time, while the user can still do something about it.
        Err(e) => tracing::warn!(target: "cookies", "[cookies] the session was not saved: {e}"),
    }
}

/// Pull the jar for every host worth asking about and write it out before
/// returning, after any write still going on.
///
/// Unconditional: the dirty bit is only a notification, and a session set before
/// the handler was registered never raises it. Call on the looper thread,
/// including at teardown **before `terminateNativeCode`**, after which there is
/// nothing to read.
pub fn flush(reason: &str) {
    if let Some(pulled) = pull(reason) {
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(pulled);
    }
    write_pending();
}

/// The engine's jar, or `None` with nothing to save. Same threads as [`pull_all`].
fn pull(reason: &str) -> Option<Pulled> {
    if !enabled() {
        return None;
    }
    let native = PULL.load(Ordering::Acquire);
    if native == 0 {
        return None;
    }

    // Run late as well as early. The startup probe says nothing round-trips
    // before the app bridge exists, and the only way to tell "too early" from
    // "wrong spelling" is to ask again once the engine is fully up.
    let push = PUSH.load(Ordering::Acquire);
    if push != 0 && std::env::var_os("CORDIAL_COOKIE_PROBE").is_some() {
        // SAFETY: `push`/`native` were resolved via symbol lookups against the
        // loaded libroblox.so (never unloaded); see `PUSH`/`PULL`'s own
        // initialisation.
        unsafe {
            probe(push as *mut std::ffi::c_void, native as *mut std::ffi::c_void, reason);
        }
    }

    let erasures = ERASURES.load(Ordering::Acquire);
    let (records, observed) = pull_all(native);
    if records.is_empty() {
        // Logged so that "the engine had nothing" can be told from "never asked",
        // but not on the periodic tick.
        if reason != "periodic" {
            tracing::debug!(
                target: "cookies",
                "[cookies] {reason}: the engine's jar is empty for all \
                 {} host(s) tried ({observed} observed); nothing saved",
                SEED_HOSTS.len() + observed
            );
        }
        return None;
    }
    Some(Pulled {
        store: secrets::active(),
        dir: crate::profile::active(),
        records,
        reason: reason.to_string(),
        erasures,
    })
}

/// A jar's punctuation, never its content: tabs and newlines mean the Netscape
/// shape, semicolons without them a `Cookie:` header.
fn shape(jar: &Jar) -> String {
    let v = jar.expose();
    let count = |c: char| v.matches(c).count();
    let widths: Vec<usize> = v.split('\t').map(|f| f.len()).collect();
    format!(
        "{} newline(s), {} tab(s), {} semicolon(s), {} equals; {} field(s) widths {:?}",
        count('\n'),
        count('\t'),
        count(';'),
        count('='),
        widths.len(),
        widths
    )
}

/// Set a marker cookie and read it straight back, for a range of domain
/// spellings, to tell a silent no-op set, mismatched spellings and a subsystem
/// not yet up apart. The marker is fake, and only byte counts are printed.
///
/// # Safety
///
/// `set_native` and `get_native` must each be a live pointer to the
/// respectively-named exported JNI native of the loaded `libroblox.so`, the
/// contract [`cordial_linker_sys::game_activity::call_static_strings`] and
/// [`cordial_linker_sys::game_activity::cookies_for_domain`] document.
pub unsafe fn probe(set_native: *mut std::ffi::c_void, get_native: *mut std::ffi::c_void, when: &str) {
    const MARKER: &str = "CORDIALPROBE=1";
    tracing::info!(target: "cookies", "[cookies] probe at {when}: set the marker, then read it back");
    for domain in ["roblox.com", ".roblox.com", "www.roblox.com", "https://roblox.com", "https://www.roblox.com/"] {
        // SAFETY: `set_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        let set =
            unsafe { cordial_linker_sys::game_activity::call_static_strings(set_native, SETTINGS, &[domain, MARKER]) };
        // SAFETY: `get_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        let got = unsafe { cordial_linker_sys::game_activity::cookies_for_domain(get_native, SETTINGS, domain) };
        match (set, got) {
            (Ok(()), Ok(jar)) => tracing::info!(
                target: "cookies",
                "{domain:<26} set ok, read back {} bytes, {}",
                jar.len(),
                shape(&jar)
            ),
            (Ok(()), Err(e)) => tracing::info!(target: "cookies", "{domain:<26} set ok, read failed: {e}"),
            (Err(e), _) => tracing::info!(target: "cookies", "{domain:<26} set failed: {e}"),
        }
    }
}

/// Hand a saved session back to the engine, returning how many domains were
/// restored. Must run before the app-bridge sequence, which starts hitting
/// `authenticated/*` at once.
///
/// # Safety
///
/// `set_native` must be a live pointer to the exported
/// `nativeSetMultipleCookies` of the loaded `libroblox.so`, the contract
/// [`cordial_linker_sys::game_activity::call_static_strings`] documents.
pub unsafe fn restore(set_native: *mut std::ffi::c_void) -> usize {
    if !enabled() {
        return 0;
    }
    let dir = crate::profile::active();
    let records = load(&dir);

    // Every stored host is asked about at save time, or one that the engine never
    // reports again would be restored and then dropped from the file.
    if let Ok(mut set) = OBSERVED.lock() {
        for (host, _) in &records {
            set.insert(host.clone());
        }
    }

    let mut restored = 0;
    for (host, jar) in &records {
        // SAFETY: `set_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe {
            cordial_linker_sys::game_activity::call_static_strings(set_native, SETTINGS, &[host.as_str(), jar.expose()])
        } {
            Ok(()) => restored += 1,
            Err(e) => tracing::warn!(target: "cookies", "[cookies] {host}: nativeSetMultipleCookies failed: {e}"),
        }
    }

    // Read it straight back: the setter returns `void` and returns cleanly even
    // when called too early to do anything. Sizes only, never the session.
    let pull = PULL.load(Ordering::Acquire);
    if restored > 0 && pull != 0 {
        for (host, jar) in &records {
            // Count cookies, not bytes: the jar comes back in the longer Netscape
            // shape.
            let wanted = jar.expose().split("; ").filter(|p| !p.is_empty()).count();
            // SAFETY: `pull as *mut std::ffi::c_void` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe {
                cordial_linker_sys::game_activity::cookies_for_domain(pull as *mut std::ffi::c_void, SETTINGS, host)
            } {
                Ok(back) => {
                    let got = to_settable(&back).split("; ").filter(|p| !p.is_empty()).count();
                    if got >= wanted {
                        tracing::debug!(target: "cookies", "[cookies] {host}: engine holds {got} cookie(s) after restore");
                    } else {
                        tracing::warn!(
                            target: "cookies",
                            "[cookies] {host}: wrote {wanted} cookie(s) but the engine holds \
                             {got}; the session did not take"
                        );
                    }
                }
                Err(e) => tracing::warn!(target: "cookies", "[cookies] {host}: could not read back: {e}"),
            }
        }
    }
    restored
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The name the file store uses, for the tests that look at the file.
    const FILE: &str = KIND.name();

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("cordial-cookie-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// Pinned to the file store: a unit test must not touch a developer's real
    /// keyring. That path is tested in `secrets.rs`.
    fn save(dir: &Path, records: &[(String, Jar)]) -> std::io::Result<()> {
        save_to(Store::File, dir, records)
    }

    fn load(dir: &Path) -> Vec<(String, Jar)> {
        load_from(Store::File, dir)
    }

    #[test]
    fn a_saved_session_is_not_readable_by_other_users() {
        // The directory is 0700 already, but a copied or synced profile may not
        // keep that; the file's mode travels with it.
        let dir = scratch("perms");
        save(&dir, &[("roblox.com".into(), Jar::from_stored("a=b".into()))]).unwrap();
        let mode = std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o177, 0, "a session must not be readable by anyone else");
    }

    #[test]
    fn a_session_survives_the_round_trip() {
        // The whole bug in one assertion: what was saved is what comes back.
        let dir = scratch("roundtrip");
        let written = vec![
            ("roblox.com".to_string(), Jar::from_stored(".ROBLOSECURITY=xxx; path=/".into())),
            (".roblox.com".to_string(), Jar::from_stored("GuestData=UserID=-1".into())),
        ];
        save(&dir, &written).unwrap();
        let read = load(&dir);
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].0, "roblox.com");
        assert_eq!(read[0].1.expose(), ".ROBLOSECURITY=xxx; path=/");
        assert_eq!(read[1].1.expose(), "GuestData=UserID=-1");
    }

    #[test]
    fn no_session_saved_reads_as_signed_out_rather_than_as_a_failure() {
        // A missing or corrupt store must present as an ordinary signed-out
        // launch. Returning an error here would turn "you were logged out" into
        // "the client would not start", which is strictly worse.
        let dir = scratch("absent");
        assert!(load(&dir).is_empty());
        std::fs::write(dir.join(FILE), "not a store at all\n\n#\n").unwrap();
        assert!(load(&dir).is_empty());
    }

    #[test]
    fn an_interrupted_write_cannot_leave_a_half_token() {
        // The temp file plus rename, observed rather than assumed: after a
        // save, the temp name must not exist, so nothing can later be mistaken
        // for a store. A reader sees the whole old file or the whole new one.
        let dir = scratch("atomic");
        save(&dir, &[("roblox.com".into(), Jar::from_stored("a=1".into()))]).unwrap();
        save(&dir, &[("roblox.com".into(), Jar::from_stored("a=2".into()))]).unwrap();
        assert!(!dir.join(format!("{FILE}.new")).exists(), "the temp file must not survive");
        assert_eq!(load(&dir)[0].1.expose(), "a=2", "the second save must win whole");
    }

    #[test]
    fn one_record_per_line_whatever_the_jar_contains() {
        // Whatever a value contains, the writer must not turn one record into two.
        let dir = scratch("layout");
        let jar = ".ROBLOSECURITY=a-value-with-a-\\-backslash; other=1";
        save(&dir, &[("roblox.com".into(), Jar::from_stored(jar.into()))]).unwrap();

        let raw = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert_eq!(raw.lines().count(), 2, "header plus exactly one record: {raw:?}");

        let read = load(&dir);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].1.expose(), jar, "and it must come back byte for byte");
    }

    #[test]
    fn escaping_round_trips_every_separator_it_has_to() {
        // Including a literal backslash, which is what makes the escape
        // reversible rather than merely usually reversible.
        for original in ["a\tb", "a\nb", "a\\b", "a\\tb", "trailing\\", ".roblox.com\tTRUE\t/\tTRUE\t0\tname\tvalue"] {
            assert_eq!(unescape(&escape(original)), original, "on {original:?}");
        }
    }

    #[test]
    fn a_store_in_the_pre_conversion_format_is_discarded_not_replayed() {
        // A Netscape-form store restores nothing while reporting success, so it
        // is treated as absent.
        let dir = scratch("stale-format");
        let netscape = "#HttpOnly_.roblox.com\tTRUE\t/\tFALSE\t0\t.ROBLOSECURITY\tvalue";
        save(
            &dir,
            &[
                ("roblox.com".into(), Jar::from_stored(netscape.into())),
                ("apis.roblox.com".into(), Jar::from_stored("a=1; b=2".into())),
            ],
        )
        .unwrap();
        let read = load(&dir);
        assert_eq!(read.len(), 1, "the Netscape-form record must not be replayed");
        assert_eq!(read[0].0, "apis.roblox.com", "and the settable one must survive");
    }

    #[test]
    fn a_host_that_would_split_a_record_is_refused() {
        // The jar is escaped because it really does contain tabs; the host is
        // not, because a host holding a separator is not something the engine
        // produces and a mangled key is a record nobody finds again.
        let dir = scratch("bad-host");
        save(
            &dir,
            &[
                ("roblox.com".into(), Jar::from_stored("good=1".into())),
                ("evil\tcom".into(), Jar::from_stored("a=1".into())),
            ],
        )
        .unwrap();
        let read = load(&dir);
        assert_eq!(read.len(), 1, "only the well-formed record survives");
        assert_eq!(read[0].0, "roblox.com");
    }

    #[test]
    fn a_web_window_gets_the_engines_jar_although_nothing_was_saved() {
        let jar = |v: &str| vec![("roblox.com".to_string(), Jar::from_stored(v.into()))];
        let live = live_or_stored(jar("GuestData=new"), || panic!("the store must not be read"));
        assert_eq!(live[0].1.expose(), "GuestData=new");
        // Before the app bridge is up the engine answers nothing.
        let stored = live_or_stored(Vec::new(), || jar("GuestData=saved"));
        assert_eq!(stored[0].1.expose(), "GuestData=saved");
    }

    /// [`ERASURES`] is the process's, so tests that sign out or care take turns.
    static TURN: Mutex<()> = Mutex::new(());

    fn pulled(dir: &Path, jar: &str) -> Pulled {
        Pulled {
            store: Store::File,
            dir: dir.to_path_buf(),
            records: vec![("roblox.com".into(), Jar::from_stored(jar.into()))],
            reason: "test".into(),
            erasures: ERASURES.load(Ordering::Acquire),
        }
    }

    fn saved(dir: &Path) -> Option<String> {
        load(dir).first().map(|(_, jar)| jar.expose().to_string())
    }

    #[test]
    fn a_slow_write_does_not_hold_the_caller_and_the_newest_jar_is_kept() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("slow");
        // A write that is stuck on the disk or the keyring.
        let stuck = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let (done, returned) = std::sync::mpsc::channel();
        let theirs = dir.clone();
        std::thread::spawn(move || {
            write_in_background(pulled(&theirs, "a=old"));
            write_in_background(pulled(&theirs, "a=new"));
            done.send(()).unwrap();
        });
        let returned = returned.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(saved(&dir), None);
        drop(stuck);
        returned.expect("the input thread waited for the write");
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while saved(&dir).is_none() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(saved(&dir).as_deref(), Some("a=new"));
    }

    #[test]
    fn a_jar_pulled_before_a_sign_out_is_not_written_after_it() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("late");
        let before = pulled(&dir, ".ROBLOSECURITY=old");
        erase_from(Store::File, &dir, true).unwrap();
        *PENDING.lock().unwrap() = Some(before);
        write_pending();
        assert_eq!(saved(&dir), None, "that would sign the user back in");
    }

    #[test]
    fn signing_out_before_the_first_flush_still_leaves_the_marker() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("early-signout");
        erase_from(Store::File, &dir, true).unwrap();
        assert_eq!(std::fs::read(dir.join(FILE)).ok(), Some(Vec::new()));
        // Nobody signed in: nothing to sign the keyring out of later.
        let dir = scratch("no-signout");
        erase_from(Store::File, &dir, false).unwrap();
        assert!(!dir.join(FILE).exists());
    }

    #[test]
    fn a_jar_does_not_print_its_contents() {
        // The guard that matters most, because the leak this prevents is a
        // one-line diagnostic somebody adds while debugging something else.
        let jar = Jar::from_stored(".ROBLOSECURITY=super-secret-value".into());
        let shown = format!("{jar:?}");
        assert!(!shown.contains("secret"), "Debug must not reveal a session");
        assert!(shown.contains("33 bytes"), "but it must still be useful: {shown}");
    }

    /// One record as `nativeGetCookiesForDomain` hands it out, in the shape
    /// measured above [`to_settable`].
    fn record(name: &str, value: &str) -> String {
        format!("#HttpOnly_.roblox.com\tTRUE\t/\tFALSE\t0\t{name}\t{value}")
    }

    #[test]
    fn what_the_engine_hands_out_becomes_what_it_takes_back() {
        // Get this wrong and the engine accepts the jar, keeps nothing, and
        // the next launch is signed out with no error anywhere.
        let jar = [
            record(".ROBLOSECURITY", "_|WARNING:-DO-NOT-SHARE-THIS.|_ABC=="),
            record("GuestData", "UserID=-1"),
            record("RBXEmpty", ""),
        ]
        .join("; ");
        assert_eq!(
            to_settable(&Jar::from_stored(jar)),
            ".ROBLOSECURITY=_|WARNING:-DO-NOT-SHARE-THIS.|_ABC==; GuestData=UserID=-1; RBXEmpty="
        );
    }

    #[test]
    fn a_record_that_is_not_netscape_shaped_is_skipped_and_the_rest_kept() {
        let jar =
            ["a=b".to_string(), "too\tfew\tfields".into(), record("", "nameless"), record("kept", "yes")].join("; ");
        assert_eq!(to_settable(&Jar::from_stored(jar)), "kept=yes");
        assert_eq!(to_settable(&Jar::from_stored(String::new())), "");
    }
}
