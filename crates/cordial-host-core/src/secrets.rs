//! Where a session is kept: the live `.ROBLOSECURITY`, a bearer token with
//! whole-account access, and the username and user id. It goes to the desktop's
//! Secret Service (`org.freedesktop.secrets`), spoken over `zbus` rather than
//! libsecret, or else to a `0600` file named in a line logged at every launch.
//! A Flatpak keeps an encrypted file instead, whose key is in that service
//! ([`sealed`]).
//! `CORDIAL_SECRET_STORE=keyring` refuses the file.
//! [ADR-012](../../../docs/adr/ADR-012-profiles-and-instances.md) has why.
//!
//! A stored session is never a prerequisite: every failure ends with a working
//! client, at worst signed out. Nothing here asks the service to unlock
//! anything, since a locked collection (the ordinary case with auto-login) must
//! not become a password dialog.
//!
//! **Nothing in this module prints a secret at any verbosity**: report a length,
//! never a body. The body is an ordinary `String`, not scrubbed on drop.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

mod choice;
mod file;
mod keyring;
mod migration;
mod portal;
mod sealed;
#[cfg(test)]
mod sealed_tests;
mod sign_in;
#[cfg(test)]
mod sign_in_tests;
#[cfg(test)]
mod snapshot_tests;
#[cfg(test)]
mod tests;

use file::{read_bounded, read_file, shred, write_private, BoundedRead};
use keyring::{ask, encode_keyring, read_keyring, read_keyring_with};
pub(crate) use keyring::{service, Answer, Ask};
use migration::adopt_file;

pub(crate) use choice::KINDS;
pub use choice::{change, overridden, requested, saved, Choice};
pub use sign_in::{sign_in, signed_out, Login};

const SERVICE: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const IFACE_SERVICE: &str = "org.freedesktop.Secret.Service";
const IFACE_COLLECTION: &str = "org.freedesktop.Secret.Collection";
const IFACE_ITEM: &str = "org.freedesktop.Secret.Item";

/// The `xdg:schema` attribute libsecret-based tools key on, so that
/// `secret-tool` and Seahorse see these items as one family rather than as
/// loose rows. Not a security boundary — attributes are a search key.
const SCHEMA: &str = "org.cordial.Session";

/// What a stored body is, as far as the service is concerned.
const CONTENT_TYPE: &str = "text/plain; charset=utf8";

/// Secret Service values are one hex ASCII line behind this prefix. The service
/// this was found on truncates text values containing newline, tab or `=`,
/// returning only the first line. Files and callers are unaffected.
const ENCODED_PREFIX: &str = "cordial-secret-hex-v1:";

/// How long the first question may take. Short because it is on the startup
/// path. A missing bus fails much faster; the budget is for a service that has
/// to be D-Bus-activated.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long any later call may take. A save runs on the looper thread, so an
/// unbounded D-Bus call would show up as the client freezing mid-game.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Which body is meant. The name is both the file name in [`Store::File`] and
/// the `store` attribute in the service, so the two backends cannot disagree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Cookies,
    Identity,
    /// What the web windows remember between runs, without the login.
    WebCookies,
}

impl Kind {
    pub const fn name(self) -> &'static str {
        match self {
            Kind::Cookies => "cookies",
            Kind::Identity => "identity",
            Kind::WebCookies => "web-cookies",
        }
    }

    /// What a person reading their keyring in Seahorse should see. Never
    /// contains a value; a label is displayed by other people's software.
    fn label(self, dir: &Path) -> String {
        let profile = dir.file_name().map(|n| n.to_string_lossy().into_owned());
        match profile {
            Some(p) => format!("Cordial: Roblox {} for profile {p:?}", self.name()),
            None => format!("Cordial: Roblox {}", self.name()),
        }
    }
}

/// Where this instance keeps a session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Store {
    /// `org.freedesktop.secrets`, keyed per profile, or a file encrypted with a key
    /// kept there.
    Keyring,
    /// A `0600` file in the profile, in plaintext. Announced, never silent.
    File,
    /// Nothing is kept: the session works, it is simply not saved. Reached by asking
    /// for `keyring` on a machine that has none, and for a profile with an encrypted
    /// file that cannot be opened, which plaintext must not stand in for.
    None,
}

impl Store {
    /// Explicit setting that makes a child process keep this selection.
    pub const fn setting_value(self) -> &'static str {
        match self {
            Store::Keyring | Store::None => "keyring",
            Store::File => "file",
        }
    }
}

/// One bounded, read-only view of a profile secret.
#[derive(Clone, Copy)]
pub struct SnapshotRequest<'a> {
    pub store: Store,
    pub profile_dir: &'a Path,
    pub kind: Kind,
    pub max_bytes: usize,
}

/// The schema and file of the engine's own secure values (`local_storage.rs` in
/// the client). Here because moving a session between stores has to take them
/// along.
pub const LOCAL_STORAGE_SCHEMA: &str = "org.cordial.LocalStorageSecureValue";
pub const LOCAL_STORAGE_FILE: &str = "local-storage-secrets.json";

/// The setting as an environment variable, which beats the one Settings saves.
/// `auto` (the default) prefers the service and falls back to the file,
/// `keyring` refuses the fallback, and `file` skips the service, which also gives
/// tests a backend that touches nobody's keyring.
///
/// Browser routing pins the resolved backend in the environment `launch.rs`
/// builds, so launcher and client cannot resolve `auto` differently.
pub const SETTING: &str = "CORDIAL_SECRET_STORE";

/// Resolve the configured store and announce the result.
///
/// The client latches this result because it is a fact about the process and
/// the announcement must not repeat on every flush. The launcher does not: it
/// can change the choice while it runs.
pub fn configured(fallback_file: &Path) -> Store {
    let (store, line) = decide(&requested(), fallback_file, usable);
    static SAID: Mutex<(String, u32)> = Mutex::new((String::new(), 0));
    let Some(line) = unless_repeated(&mut SAID.lock().unwrap_or_else(|p| p.into_inner()), line) else {
        return store;
    };
    if worth_a_warning(&requested(), store) {
        tracing::warn!(target: "secrets", "{line}");
    } else {
        tracing::info!(target: "secrets", "{line}");
    }
    store
}

/// The launcher resolves the store on each use, which crowds a log report. A line
/// is said when it changes, and otherwise at the 4th, 8th, 16th... time with the
/// count. Not at the 2nd: the launcher resolves it twice as it starts.
fn unless_repeated(said: &mut (String, u32), line: String) -> Option<String> {
    if said.0 != line {
        *said = (line.clone(), 1);
        return Some(line);
    }
    said.1 = said.1.saturating_add(1);
    (said.1 >= 4 && said.1.is_power_of_two()).then(|| format!("{line} ({} times now)", said.1))
}

/// Plaintext nobody asked for, or nothing kept at all. `file` by request is
/// somebody's choice and not worth a warning at every launch.
fn worth_a_warning(requested: &str, store: Store) -> bool {
    store != Store::Keyring && requested != "file"
}

/// The choice, without the printing or the bus. The probe is a closure so that
/// `file` costs no D-Bus round trip on the startup path, and so that a locked
/// keyring can be tested without locking anybody's real one.
fn decide(requested: &str, fallback_file: &Path, probe: impl FnOnce() -> Result<(), String>) -> (Store, String) {
    match requested {
        "file" => (
            Store::File,
            format!(
                "the session is kept in plaintext at {}, by request ({SETTING} or Settings)",
                fallback_file.display()
            ),
        ),
        "keyring" | "auto" | "" => match probe() {
            Ok(()) => (
                Store::Keyring,
                "the session is kept in the desktop secret service \
                 (org.freedesktop.secrets), or in a Flatpak encrypted with a key kept there; \
                 nothing is written in plaintext"
                    .to_string(),
            ),
            Err(why) if requested == "keyring" => (
                Store::None,
                format!(
                    "the keyring was asked for ({SETTING} or Settings), and {why}. This session \
                     will not be saved; you will sign in again next launch."
                ),
            ),
            Err(why) if fallback_file.parent().is_some_and(sealed::present) => (
                Store::None,
                format!(
                    "{why}, and this profile's sign-in is in an encrypted file that needs it. It is \
                     left as it is. This session will not be saved, as it would be in plaintext."
                ),
            ),
            Err(why) => (
                Store::File,
                format!(
                    "{why}, so the session falls back to a 0600 file at {}. \
                     Anything that can read your files can take the account. \
                     Set {SETTING}=keyring to refuse this and stay signed out instead.",
                    fallback_file.display()
                ),
            ),
        },
        other => (
            Store::File,
            format!(
                "{SETTING}={other:?} is not one of auto, keyring, file; \
                 treating it as file, which keeps the session in plaintext at {}",
                fallback_file.display()
            ),
        ),
    }
}

/// Whether the sign-in of the profile at `dir` is in an encrypted file.
pub fn encrypted(dir: &Path) -> bool {
    sealed::present(dir)
}

/// Whether the service is there *and* open, without asking it to open.
pub fn usable() -> Result<(), String> {
    ask(Ask::Usable, PROBE_TIMEOUT).map(|_| ())
}

/// Read a body back. `None` covers missing, locked, unreadable and malformed
/// alike: each is a signed-out launch, never a client that will not start.
pub fn load(store: Store, dir: &Path, kind: Kind) -> Option<String> {
    let body = load_with(store, dir, kind, &service);
    if let Some(body) = body.as_deref().filter(|_| kind == Kind::Cookies) {
        remember_kept(dir, body);
    }
    body
}

/// Whether a sign-out has left its marker: an empty file under the kind's name,
/// for "signed out, and the keyring may not know yet". No body is ever empty.
fn is_marker(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() == 0)
}

/// Whether a body holds a signed-in session, or is to be treated like one. Only
/// the engine's cookies can be without: an identity is never written for nobody,
/// and the web windows' cookies say themselves whose they are. The engine's jar
/// is not empty while signed out, so being there says nothing.
fn holds_session(kind: Kind, body: &str) -> bool {
    kind != Kind::Cookies || session_in(body).is_some()
}

fn session_in(body: &str) -> Option<&str> {
    body.split(['\t', '\n', ';'])
        .filter_map(|pair| pair.trim_start().strip_prefix(".ROBLOSECURITY="))
        .find(|value| !value.is_empty())
}

/// A sign-out owed to whichever profile is next made at `dir`, kept beside the
/// directory because the directory is going.
fn owed(dir: &Path, kind: Kind) -> PathBuf {
    let profile = dir.file_name().unwrap_or_default().to_string_lossy();
    dir.with_file_name(format!(".{profile}.signed-out-{}", kind.name()))
}

/// For a profile deleted while the keyring could not be reached. Its items are
/// keyed by the path, so a new profile of that name would be handed them.
pub(crate) fn owe_sign_out(dir: &Path, kind: Kind) -> std::io::Result<()> {
    std::fs::File::create(owed(dir, kind)).map(drop)
}

/// Turn what is owed into the ordinary marker, once there is a profile to hold
/// it. Before anything can have been saved there, so never over a new login.
fn settle_owed(dir: &Path, kind: Kind) {
    let owed = owed(dir, kind);
    if owed.exists() && (dir.join(kind.name()).exists() || write_private(dir, kind.name(), "").is_ok()) {
        let _ = std::fs::remove_file(owed);
    }
}

pub(crate) fn load_with(store: Store, dir: &Path, kind: Kind, ask: &dyn Fn(Ask) -> Answer) -> Option<String> {
    settle_owed(dir, kind);
    match store {
        // Neither read nor deleted: whoever asked for keyring-or-nothing asked
        // to be signed out, not to lose a file they may still want. Say it is
        // there.
        Store::None => {
            let path = dir.join(kind.name());
            if path.exists() && !is_marker(&path) {
                tracing::warn!(
                    target: "secrets",
                    "{} is present in plaintext at {} and is being ignored, \
                     because only the keyring was asked for ({SETTING} or Settings). \
                     Delete it if you no longer want it there.",
                    kind.name(),
                    path.display()
                );
            }
            None
        }
        Store::File => read_file(&dir.join(kind.name())).filter(|body| !body.is_empty()),
        Store::Keyring => {
            // Finish the sign-out the keyring missed, rather than reading back
            // the login it was for.
            if is_marker(&dir.join(kind.name())) {
                if let Err(why) = erase_with(store, dir, kind, ask) {
                    tracing::warn!(target: "secrets", "{}: signed out, but not yet removed ({why})", kind.name());
                }
                return None;
            }
            // A file here is taken to be newer than the keyring item, because
            // adopting one shreds it, so it is adopted before the service is
            // read. That also migrates an older install on its first launch.
            if let Some(body) = adopt_file(dir, kind, ask) {
                return Some(body);
            }
            // Under the profile's claim, which reading it is not always ([`snapshot`]).
            if let Err(why) = ask(Ask::Move(dir.display().to_string())) {
                tracing::warn!(target: "secrets", "not moved out of the keyring ({why})");
            }
            match read_keyring_with(ask, &attributes(dir, kind)) {
                Ok(body) => body,
                Err(why) => {
                    tracing::warn!(
                        target: "secrets",
                        "{}: not read back ({why}); signed out",
                        kind.name()
                    );
                    None
                }
            }
        }
    }
}

/// Read exactly what a runtime load would consume, without changing storage.
///
/// The keyring runtime adopts a readable plaintext file before consulting the
/// service, unless the file is signed out and the service's copy is not. Routing
/// follows that precedence but deliberately leaves the file and keyring
/// untouched. Missing, locked, malformed and oversized values all
/// fail closed.
pub fn snapshot(request: SnapshotRequest<'_>) -> Option<Vec<u8>> {
    snapshot_with(request, read_keyring)
}

fn snapshot_with(
    request: SnapshotRequest<'_>,
    keyring_read: impl FnOnce(&HashMap<String, String>) -> Result<Option<String>, String>,
) -> Option<Vec<u8>> {
    let file = || read_bounded(&request.profile_dir.join(request.kind.name()), request.max_bytes);
    let signed_in = |bytes: &[u8]| holds_session(request.kind, &String::from_utf8_lossy(bytes));
    match request.store {
        Store::None => None,
        Store::File => match file() {
            BoundedRead::Present(bytes) => (!bytes.is_empty()).then_some(bytes),
            BoundedRead::Unavailable | BoundedRead::TooLarge => None,
        },
        Store::Keyring => match file() {
            // Empty is a sign-out: the keyring behind it is not read.
            BoundedRead::Present(bytes) if bytes.is_empty() => None,
            BoundedRead::Present(bytes) if signed_in(&bytes) => Some(bytes),
            BoundedRead::Present(bytes) => match keyring_read(&attributes(request.profile_dir, request.kind)) {
                Ok(Some(kept)) if kept.len() <= request.max_bytes && signed_in(kept.as_bytes()) => {
                    Some(kept.into_bytes())
                }
                _ => Some(bytes),
            },
            BoundedRead::TooLarge => None,
            BoundedRead::Unavailable if owed(request.profile_dir, request.kind).exists() => None,
            BoundedRead::Unavailable => {
                let body = keyring_read(&attributes(request.profile_dir, request.kind)).ok()??;
                (body.len() <= request.max_bytes).then(|| body.into_bytes())
            }
        },
    }
}

/// Write a body. A failure is returned, never swallowed: the user has to hear
/// that the session was not saved when it happens, not find out by being signed
/// out at the next launch. [`Store::None`] writes nothing and is `Ok`.
pub fn save(store: Store, dir: &Path, kind: Kind, body: &str) -> std::io::Result<()> {
    let saved = save_with(store, dir, kind, body, &service);
    if kind == Kind::Cookies {
        note_unsaved(store, dir, body, &saved);
    }
    saved
}

/// Left in the profile while the newest sign-in could not be saved, for the
/// launcher to say so: the client that found out has no window of its own for it.
const UNSAVED: &str = "sign-in-not-saved";

/// Why a sign-in was not saved, as far as a user can act on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsaved {
    Keyring,
    DiskFull,
    Other,
}

/// A hash of the login each profile's store is known to hold.
static KEPT: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

fn hash_of(session: &str) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    session.hash(&mut hasher);
    hasher.finish()
}

fn remember_kept(dir: &Path, body: &str) {
    if let Some(session) = session_in(body) {
        KEPT.lock().unwrap_or_else(|p| p.into_inner()).insert(dir.into(), hash_of(session));
    }
}

/// The jar is saved every 30 seconds, mostly unchanged, so a keyring that locks
/// during a game refuses saves of a login it already has. That one is not lost.
fn kept_already(dir: &Path, body: &str) -> bool {
    let kept = KEPT.lock().unwrap_or_else(|p| p.into_inner()).get(dir).copied();
    kept.is_some() && kept == session_in(body).map(hash_of)
}

fn note_unsaved(store: Store, dir: &Path, body: &str, saved: &std::io::Result<()>) {
    if saved.is_ok() && store != Store::None {
        remember_kept(dir, body);
    }
    let why = match saved {
        Err(_) if kept_already(dir, body) => None,
        Err(e) if crate::cause::of(&e.to_string()) == "disk full" => Some("disk"),
        Err(_) if store == Store::File => Some("other"),
        Err(_) => Some("keyring"),
        Ok(()) if store == Store::None => Some("keyring"),
        Ok(()) => None,
    };
    let note = dir.join(UNSAVED);
    // Best effort: a full disk may refuse this too.
    let _ = match why.filter(|_| holds_session(Kind::Cookies, body)) {
        Some(why) => std::fs::write(note, why),
        None => std::fs::remove_file(note),
    };
}

/// The note [`save`] left, once: reading it removes it.
pub fn take_unsaved(dir: &Path) -> Option<Unsaved> {
    let note = dir.join(UNSAVED);
    let why = std::fs::read_to_string(&note).ok()?;
    let _ = std::fs::remove_file(note);
    Some(match why.as_str() {
        "keyring" => Unsaved::Keyring,
        "disk" => Unsaved::DiskFull,
        _ => Unsaved::Other,
    })
}

fn save_with(store: Store, dir: &Path, kind: Kind, body: &str, ask: &dyn Fn(Ask) -> Answer) -> std::io::Result<()> {
    match store {
        Store::None => Ok(()),
        Store::File => {
            // A session leaving the file is a sign-out, announced or not: neither
            // notification has been seen to fire, and the keyring may not know.
            // The flush after a marker is signed out too, and keeps it.
            let signed_out = !holds_session(kind, body)
                && read_file(&dir.join(kind.name())).is_some_and(|old| old.is_empty() || holds_session(kind, &old));
            write_private(dir, kind.name(), if signed_out { "" } else { body })
        }
        // No such rule here, and no refusing a signed-out jar over a signed-in
        // item: without a sign-out event, this write may be all that records one.
        Store::Keyring => {
            let attrs = attributes(dir, kind);
            ask(Ask::Write { attrs: attrs.clone(), label: kind.label(dir), body: encode_keyring(body) })
                .map_err(std::io::Error::other)?;
            // The next launch takes a file here over the item just written. A
            // sign-out's marker would remove it, and a file a failed adoption
            // left would replace it.
            let file = dir.join(kind.name());
            if is_marker(&file) {
                std::fs::remove_file(file)?;
                return Ok(());
            }
            match read_file(&file) {
                None => Ok(()),
                // Possibly the only copy of a login.
                Some(old) if holds_session(kind, &old) && !holds_session(kind, body) => Ok(()),
                Some(_) => match read_keyring_with(ask, &attrs) {
                    Ok(Some(back)) if back == body => shred(&file),
                    // Not destroyed on the service's word alone (`adopt_file`),
                    // so it has to hold the newer body.
                    _ => write_private(dir, kind.name(), body),
                },
            }
        }
    }
}

/// Remove a body. Absent is success: the state being asked for is "nothing
/// saved", and that is already true. A keyring item that cannot be removed from
/// here is covered by an empty file, which [`load`] acts on later.
pub fn erase(store: Store, dir: &Path, kind: Kind) -> std::io::Result<()> {
    erase_with(store, dir, kind, &service)
}

pub(crate) fn erase_with(store: Store, dir: &Path, kind: Kind, ask: &dyn Fn(Ask) -> Answer) -> std::io::Result<()> {
    // The file goes whichever store is active, since a profile that has used the
    // file backend can still have one. A stale identity after logout would look
    // signed in for a cookie the server has thrown away. The keyring is only
    // touched under `Store::Keyring`.
    let file = dir.join(kind.name());
    // A signed-out jar is what a launch with the keyring locked saves, and is
    // nothing to sign out of.
    let signed_in = is_marker(&file) || read_file(&file).is_some_and(|old| holds_session(kind, &old));
    if file.exists() {
        shred(&file)?;
    }
    // `file`, with nothing saved here, has nothing to have signed out of.
    if store == Store::File && !signed_in {
        return Ok(());
    }
    // Left before the keyring is asked, and kept unless it answers.
    let marked = write_private(dir, kind.name(), "");
    if store != Store::Keyring {
        return marked;
    }
    ask(Ask::Remove(attributes(dir, kind))).map_err(std::io::Error::other)?;
    if marked.is_ok() {
        std::fs::remove_file(&file)?;
    }
    Ok(())
}

/// Remove the engine's secure values for a profile. A search matches whole
/// attribute values, so a path that begins with this one is not matched.
pub(crate) fn erase_engine_values(dir: &Path, ask: &dyn Fn(Ask) -> Answer) -> Result<(), String> {
    ask(Ask::Remove(choice::local_attributes(dir))).map(drop)
}

/// One of the engine's secure values.
pub fn engine_value(dir: &Path, user: i64, key: &str) -> Result<Option<String>, String> {
    service(Ask::Read(engine_attributes(dir, user, Some(key))))
}

pub fn set_engine_value(dir: &Path, user: i64, key: &str, value: &str) -> Result<(), String> {
    let attrs = engine_attributes(dir, user, Some(key));
    service(Ask::Write { attrs, label: choice::local_label(dir, key), body: value.to_string() }).map(drop)
}

/// Remove one of an account's values, or without a `key` all of them.
pub fn remove_engine_values(dir: &Path, user: i64, key: Option<&str>) -> Result<(), String> {
    service(Ask::Remove(engine_attributes(dir, user, key))).map(drop)
}

fn engine_attributes(dir: &Path, user: i64, key: Option<&str>) -> HashMap<String, String> {
    let mut attrs = choice::local_attributes(dir);
    attrs.insert("user".to_string(), user.to_string());
    attrs.extend(key.map(|key| ("key".to_string(), key.to_string())));
    attrs
}

/// Where a session is kept, for a startup line to name.
pub fn where_kept(store: Store, dir: &Path, kind: Kind) -> String {
    match store {
        Store::Keyring if sealed::present(dir) => "an encrypted file in the profile".to_string(),
        Store::Keyring => "the desktop secret service".to_string(),
        Store::File => dir.join(kind.name()).display().to_string(),
        Store::None => "nowhere; this session is not being saved".to_string(),
    }
}

/// How the service tells one profile's session from another's. Keyed by the
/// profile's **full path**, not its name: every scratch `XDG_DATA_HOME` also has
/// a profile called `default`, and keying on the name would let it read,
/// overwrite and delete the session somebody actually plays on.
fn attributes(dir: &Path, kind: Kind) -> HashMap<String, String> {
    HashMap::from([
        ("xdg:schema".to_string(), SCHEMA.to_string()),
        ("application".to_string(), "cordial".to_string()),
        ("profile".to_string(), dir.display().to_string()),
        ("store".to_string(), kind.name().to_string()),
    ])
}
