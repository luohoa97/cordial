//! The session, kept across a restart, because the engine will not keep it.
//!
//! **The engine holds its cookies in memory only.** A complete
//! `CORDIAL_TRACE_PATHS=1` inventory shows it opening no cookie jar and no
//! credential store, so no shutdown hook can flush one. On Android the *Java*
//! side persists them, so Cordial is the Java side and the custodian of a session
//! token. [ADR-012](../../../docs/adr/ADR-012-profiles-and-instances.md) records
//! that reversal. **The cookie is necessary and not sufficient**:
//! [`crate::identity`] is the other half, and neither alone signs anybody in.
//!
//! The store is [`crate::secrets`]: `org.freedesktop.secrets` keyed by profile
//! path, a `0600` file with a warning where there is no service, and never a
//! blocked launch or a prompt.
//!
//! Two things about the engine's contract (`docs/design/sign-in.md` §8), each of
//! which otherwise gives a successful call and a silently empty jar:
//!
//! The cookie natives do nothing until the app bridge exists, that is from
//! `nativeAppBridgeV2InitWithParams` onwards.
//!
//! The getter and the setter do not speak the same language.
//! `nativeGetCookiesForDomain` returns Netscape `cookies.txt` records joined by
//! `"; "`; `nativeSetMultipleCookies` wants `name=value` pairs. [`to_settable`]
//! converts, and the store holds the converted form.
//!
//! **Nothing in this module logs a cookie value.** The type carrying one is
//! [`Jar`], whose `Debug` prints a length; getting at the bytes takes a
//! deliberate `expose()`, used for the write to disk, the hand-off to the engine
//! and the separator counting in [`shape`]. Every diagnostic reports a count or a
//! size.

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

/// Domains asked for even before anything has been observed.
///
/// The first launch after a sign-in has an engine full of cookies and an empty
/// set of observed hosts, because the handler only fires on *changes*. Seeding
/// the hosts the capture shows Roblox actually setting cookies on means that
/// launch still saves something.
const SEED_HOSTS: [&str; 4] = ["roblox.com", ".roblox.com", "apis.roblox.com", "auth.roblox.com"];

const SETTINGS: &str = "com/roblox/engine/jni/NativeSettingsInterface";

/// `nativeGetCookiesForDomain`, as an address, once `bin/load/` has resolved it.
///
/// An `AtomicUsize` rather than a `*mut c_void` because the pull happens on the
/// looper thread while the engine's callback that marks it needed arrives on
/// the engine's own HTTP thread, and a raw pointer is not `Send`.
static PULL: AtomicUsize = AtomicUsize::new(0);

/// `nativeSetMultipleCookies`, kept for the same reason as `PULL`. Needed after
/// startup as well as during it, because the probe that establishes whether the
/// two natives round-trip has to be able to run late, once the engine is fully
/// up, to tell a timing problem from a format one.
static PUSH: AtomicUsize = AtomicUsize::new(0);

/// Hosts the engine has told us its jar changed for.
static OBSERVED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Set by the engine's callback, cleared by the flush. The callback itself does
/// no work beyond this: it runs on the engine's HTTP thread, inside the
/// engine's own `Set-Cookie` handling, and calling back into the engine to read
/// the jar from there would be re-entering it on its own thread.
static DIRTY: AtomicBool = AtomicBool::new(false);

/// Whether persistence is on at all. The control for every measurement in this
/// area: same binary, same profile, one thing different.
pub fn enabled() -> bool {
    std::env::var_os("CORDIAL_SKIP_COOKIES").is_none()
}

/// Where the store would live as a file, for the profile this instance runs.
///
/// Kept because a `Store::File` fallback still puts one there and people need
/// to be able to find it. It is no longer where the session normally is; use
/// [`where_kept`] for anything the user reads.
pub fn path() -> PathBuf {
    crate::profile::active().join(KIND.name())
}

/// Where this instance is actually keeping the session, in words.
pub fn where_kept() -> String {
    secrets::where_kept(secrets::active(), &crate::profile::active(), KIND)
}

/// The sink `native/cookies.cpp` calls with each host whose cookies changed.
///
/// Deliberately tiny, and deliberately not doing the read here — see `DIRTY`.
///
/// # Safety
///
/// `host`, if non-null, must be a nul-terminated C string valid for the
/// duration of the call. Only `native/cookies.cpp` ever calls this, through
/// the function pointer [`cordial_linker_sys::game_activity::cookies_register_handler`]
/// installs, and it holds to that contract.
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

/// Turn what the engine hands out into what the engine will take back.
///
/// `nativeSetMultipleCookies` accepts `name=value` pairs, a `Cookie:` header.
/// Fed `nativeGetCookiesForDomain`'s output unchanged it reports nothing wrong and
/// holds **nothing**. That output is Netscape `cookies.txt` records
///
/// ```text
/// #HttpOnly_.roblox.com <TAB> TRUE <TAB> / <TAB> FALSE <TAB> 0 <TAB> NAME <TAB> VALUE
/// ```
///
/// joined by `"; "` rather than by a newline. So split on the record separator,
/// take the last two tab-separated fields of each, and rebuild the header form. A
/// record without at least seven fields is skipped rather than guessed at.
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

/// Make a jar survive being one line of a tab-separated file.
///
/// **Leaving this out silently loses the session**: the engine's jar is full of
/// tabs, and a store that drops records containing one writes only its header and
/// reports success. So escape rather than reject; the rejection is kept
/// underneath for anything still anomalous.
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

/// The same, against a named store rather than this instance's.
///
/// Split out so the tests can exercise the parser against a file without
/// reaching into anybody's keyring, and so a keyring round trip can be tested
/// as itself. The public entry point above is the only thing that consults the
/// process-wide choice.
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
        // Reject a record that is not in the form the engine will take back.
        //
        // This is not defensive programming, it is a bug that reached a real
        // account. Before `to_settable` existed the store held the engine's own
        // Netscape output, and `nativeSetMultipleCookies` accepts that and
        // discards it — so a session restored from such a file reported five
        // domains restored and left the engine holding nothing. It reproduces
        // exactly: plant a Netscape-form store and every domain says "wrote 6
        // cookie(s) but the engine holds 0".
        //
        // Detected by shape rather than by a version number in the header,
        // because the header did say v1 the whole time and the format changed
        // underneath it. A settable jar is `name=value` pairs: it has an `=`
        // and cannot contain a tab.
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
///
/// The single writer this used to be — `write_private`, the `0600` temp file
/// plus rename that [`crate::identity`] shares rather than copies — moved into
/// `secrets.rs` when the file stopped being the only place a session can live.
/// It is still the only thing in Cordial that writes one to disk; there is
/// still no second writer to get the mode or the rename wrong.
pub fn save(dir: &Path, records: &[(String, Jar)]) -> std::io::Result<()> {
    save_to(secrets::active(), dir, records)
}

fn save_to(store: Store, dir: &Path, records: &[(String, Jar)]) -> std::io::Result<()> {
    let mut body = String::new();
    writeln!(body, "{HEADER}").expect("writing to a String cannot fail");
    for (host, jar) in records {
        // The jar is escaped, because it genuinely does contain tabs — see
        // `escape`. The *host* is not, and a host containing a separator is
        // not something the engine produces, so it is refused rather than
        // encoded: a record whose key had to be mangled to fit is a record
        // that will not be found again.
        if host.contains(['\t', '\n']) {
            continue;
        }
        writeln!(body, "{host}\t{}", escape(jar.expose())).expect("writing to a String cannot fail");
    }
    secrets::save(store, dir, KIND, &body)
}

/// How often the jar is written out even if nothing has announced a change.
///
/// A timer rather than pure event-driven, because the event is not trusted. The
/// engine's `onSetCookie` callback is registered and *ought* to fire, but it has
/// never been seen to under Cordial — no response in a logged-out run carries a
/// `Set-Cookie`, and the capture's cookie traffic comes from requests Roblox's
/// Java code makes and Cordial does not. Depending on it would mean a session
/// established mid-session is written only at a clean exit, and lost entirely if
/// the client is killed. Thirty seconds costs one pull of a small string.
const FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Pull and write when something has changed, and periodically regardless.
///
/// The hot path: called once per looper poll, so both cheap checks come before
/// anything that touches the engine or the disk.
pub fn flush_if_dirty() {
    if DIRTY.swap(false, Ordering::AcqRel) {
        flush("changed");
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
        flush("periodic");
    }
}

/// Pull the jar for every host worth asking about and write it out.
///
/// Unconditional, because the dirty bit is a *notification* and not the state.
/// The engine only calls back on a `Set-Cookie`, so a session established
/// before the handler was registered — or refreshed by a path that does not go
/// through that callback — would never set the bit, and waiting for it would
/// mean saving nothing on exactly the launch that has something to save. That
/// mistake is what the first run of this code actually did.
///
/// Called from the looper thread, including once during teardown while the
/// engine is still up: the jar lives in the engine, and after
/// `terminateNativeCode` there is nothing left to read it out of.
pub fn flush(reason: &str) {
    if !enabled() {
        return;
    }
    let native = PULL.load(Ordering::Acquire);
    if native == 0 {
        return;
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
            // Converted on the way out, not on the way in. The store holds the
            // form the engine will accept back, so a restore is a straight
            // hand-over and the one place that has to understand the engine's
            // output format is this one.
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
    if records.is_empty() {
        // Said out loud rather than passed over in silence. "The engine had
        // nothing" and "Cordial never asked" are different failures, and the
        // first version of this printed neither, which cost a run to work out.
        // Not on the periodic tick, though: a signed-out session would repeat
        // it every thirty seconds for the life of the client.
        if reason != "periodic" {
            tracing::debug!(
                target: "cookies",
                "[cookies] {reason}: the engine's jar is empty for all \
                 {} host(s) tried ({observed} observed); nothing saved",
                SEED_HOSTS.len() + observed
            );
        }
        return;
    }

    let dir = crate::profile::active();
    match save(&dir, &records) {
        Ok(()) => {
            let bytes: usize = records.iter().map(|(_, j)| j.len()).sum();
            tracing::debug!(
                target: "cookies",
                "[cookies] {reason}: saved {} domain(s), {bytes} bytes to {}",
                records.len(),
                where_kept()
            );
        }
        // Said out loud, every time, rather than counted and reported at exit.
        // A session that was not stored is something the user has to hear about
        // while they can still do something about it; the alternative is them
        // assuming they are signed in and finding out at the next launch.
        Err(e) => tracing::warn!(target: "cookies", "[cookies] the session was not saved: {e}"),
    }
}

/// A jar's punctuation, and never its content.
///
/// Which format the engine hands back decides how the store has to be written,
/// and the first version of this code assumed a single line of
/// `name=value; name=value` and silently dropped every record that was not.
/// Counting separators settles it without printing a byte of anybody's session:
/// tabs and newlines mean the Netscape `cookies.txt` shape, semicolons without
/// them mean a `Cookie:` header.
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

/// Set a marker through `nativeSetMultipleCookies` and immediately read it back
/// through `nativeGetCookiesForDomain`, for a range of domain spellings.
///
/// It tells apart a set that was a silent no-op, two natives keying on different
/// spellings of a domain, and a cookie subsystem not yet up. The marker is an
/// obviously fake value, so this never handles a real session, and only byte
/// counts are printed.
///
/// # Safety
///
/// `set_native` and `get_native` must each be a live pointer to the
/// respectively-named exported JNI native, resolved via a symbol lookup
/// against the loaded `libroblox.so` (never unloaded), the same contract
/// [`cordial_linker_sys::game_activity::call_static_strings`] and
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

/// Hand a saved session back to the engine.
///
/// Returns how many domains were restored, for the caller to report. Must run
/// before the app-bridge sequence starts: the engine begins hitting
/// `authenticated/*` endpoints as soon as that chain runs, and a cookie that
/// arrives after the first 401 is a cookie that arrived too late.
///
/// # Safety
///
/// `set_native` must be a live pointer to the exported
/// `nativeSetMultipleCookies`, resolved via a symbol lookup against the
/// loaded `libroblox.so` (never unloaded) -- the same contract
/// [`cordial_linker_sys::game_activity::call_static_strings`] documents.
pub unsafe fn restore(set_native: *mut std::ffi::c_void) -> usize {
    if !enabled() {
        return 0;
    }
    let dir = crate::profile::active();
    let records = load(&dir);

    // Every host in the store is a host worth asking about at save time.
    //
    // Without this the save only ever pulls `SEED_HOSTS` plus whatever the
    // engine's callback happened to report, so a domain that reached the store
    // once — `friends.roblox.com`, say — is restored, never re-pulled, and
    // dropped from the file at the next save. Observed doing exactly that: five
    // domains in, four out, on every launch. A session decaying by one domain
    // at a time is the kind of fault that gets blamed on Roblox.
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

    // Read it straight back, because `nativeSetMultipleCookies` returns `void`
    // and returned cleanly for the entire time it was being called too early to
    // do anything at all. "The call succeeded" is not evidence the engine took
    // the cookie; the only evidence is the jar afterwards. Sizes only — this
    // runs on every launch that has a session, and a session must never reach a
    // log.
    let pull = PULL.load(Ordering::Acquire);
    if restored > 0 && pull != 0 {
        for (host, jar) in &records {
            // Cookies counted rather than bytes compared: the jar comes back in
            // the engine's own Netscape-ish shape, which is longer than the
            // header form that went in, so a byte comparison would say "bigger,
            // fine" for a jar that had actually thrown the session away.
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

    /// Everything below is about the *format* — escaping, the stale-format
    /// rejection, one record per line — so it is pinned to the file store
    /// rather than run against whatever `secrets::active()` resolves to on the
    /// machine the tests happen to be on. A unit test that reached into a
    /// developer's real keyring would behave differently on the one machine
    /// where behaviour matters, and would leave rows in it afterwards. The
    /// keyring path is tested as itself, in `secrets.rs`.
    fn save(dir: &Path, records: &[(String, Jar)]) -> std::io::Result<()> {
        save_to(Store::File, dir, records)
    }

    fn load(dir: &Path) -> Vec<(String, Jar)> {
        load_from(Store::File, dir)
    }

    #[test]
    fn a_saved_session_is_not_readable_by_other_users() {
        // The profile directory is already 0700, so this is the second lock on
        // the same door. It is worth having because a profile directory can be
        // copied, archived or synced by something that does not preserve the
        // directory's mode, and the file's own mode travels with it.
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
        // This test used to assert that a tab-separated Netscape jar survived
        // the file, which was right when the store held the engine's raw output
        // and became wrong the moment `to_settable` landed — the store holds the
        // settable form now, and `load` rejects anything else on purpose. Kept,
        // rewritten, because the property it was really guarding still matters:
        // whatever a value contains, the writer must not turn one record into
        // two.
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
        // This one reached a real account. Before `to_settable` existed the
        // store held the engine's own Netscape output; `nativeSetMultipleCookies`
        // accepts that and discards it, so the restore reported five domains
        // restored and left the engine holding nothing. Feeding it to the engine
        // is strictly worse than treating the file as absent, because the user
        // is signed out either way and only one of the two says why.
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
