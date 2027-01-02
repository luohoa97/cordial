//! Who is signed in, kept across a restart, because the cookie is not enough.
//!
//! Roblox asks Cordial's Java mirrors (`NativeUserJavaInterface`,
//! `StartAppParams`) who is signed in, and told user 0 it routes to Landing
//! without touching the network, whatever cookie [`crate::cookies`] restored
//! (`docs/design/sign-in.md` §9).
//!
//! The identity comes from the engine's `DID_LOG_IN` notification:
//!
//! ```text
//! onDataModelNotification: Received type(DID_LOG_IN, 28), data({"username":…,
//!   "membershipType":0,"isUnder13":false,"hasRobloxSubscription":false,
//!   "countryCode":…,"userId":…,"displayName":…})
//! ```
//!
//! It fires on a login, not on a restore, so the launch that signs in is the one
//! that captures it.
//!
//! **Never print a username or user id** at any verbosity: [`Identity`]'s `Debug`
//! reports lengths. The store is [`crate::secrets`] (ADR-012).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::secrets::{self, Kind, Store};
use cordial_host_core::cause;

/// What the store is called. No extension, for the same reason the cookie
/// store has none: it is not a document anybody should open.
const KIND: Kind = Kind::Identity;

/// A store from a future schema is refused rather than half-read.
const SCHEMA: u64 = 1;

/// The identity the mirrors answer from, once something has established one.
static CURRENT: Mutex<Option<Identity>> = Mutex::new(None);

/// Who is signed in, in `DID_LOG_IN`'s own field names, so one extraction reads a
/// notification and a saved file.
#[derive(Clone, PartialEq)]
pub struct Identity {
    user_id: i64,
    username: String,
    display_name: String,
    membership_type: i64,
    is_under13: bool,
    has_subscription: bool,
    country_code: String,
}

/// Lengths, never values. The leak this guards against is a one-line diagnostic
/// somebody adds while debugging something else — the same reasoning as
/// `cookies::Jar`, and worth the same guard, because a username is a person.
impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Identity(id present, username {} bytes, display name {} bytes, membership {}, \
             under13 {}, subscription {})",
            self.username.len(),
            self.display_name.len(),
            self.membership_type,
            self.is_under13,
            self.has_subscription
        )
    }
}

impl Identity {
    pub fn user_id(&self) -> i64 {
        self.user_id
    }
    pub fn username(&self) -> &str {
        &self.username
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    pub fn membership_type(&self) -> i64 {
        self.membership_type
    }
    pub fn is_under13(&self) -> bool {
        self.is_under13
    }
    pub fn has_subscription(&self) -> bool {
        self.has_subscription
    }
    pub fn country_code(&self) -> &str {
        &self.country_code
    }
}

/// Whether the identity is restored and captured at all. The control,
/// `CORDIAL_SKIP_IDENTITY`, is separate from `CORDIAL_SKIP_COOKIES` on purpose.
pub fn enabled() -> bool {
    std::env::var_os("CORDIAL_SKIP_IDENTITY").is_none()
}

/// Where the store would live as a file, for the `Store::File` fallback. For
/// anything a person reads, use [`where_kept`].
pub fn path() -> PathBuf {
    crate::profile::active().join(KIND.name())
}

/// Where this instance is actually keeping the identity, in words.
pub fn where_kept() -> String {
    secrets::where_kept(secrets::active(), &crate::profile::active(), KIND)
}

/// The account last known to be signed in, for telling accounts apart. Nothing
/// may print it.
pub fn current_user_id() -> Option<i64> {
    CURRENT.lock().ok()?.as_ref().map(Identity::user_id)
}

/// Pull an identity out of the engine's field names, for both the notification and
/// the disk.
///
/// **A zero user id or empty username is refused**: it is "nobody is signed in",
/// and storing it would hand that back as an account on every launch.
fn from_fields(v: &serde_json::Value) -> Option<Identity> {
    let user_id = v.get("userId")?.as_i64()?;
    let username = v.get("username")?.as_str()?.to_string();
    if user_id == 0 || username.is_empty() {
        return None;
    }
    Some(Identity {
        user_id,
        username,
        display_name: v.get("displayName").and_then(|d| d.as_str()).unwrap_or_default().to_string(),
        // Absent rather than zero if the engine ever stops sending it: these
        // three are what a signed-out client already claims, so defaulting to
        // them cannot invent a membership or a subscription.
        membership_type: v.get("membershipType").and_then(|m| m.as_i64()).unwrap_or(0),
        is_under13: v.get("isUnder13").and_then(|u| u.as_bool()).unwrap_or(false),
        has_subscription: v.get("hasRobloxSubscription").and_then(|s| s.as_bool()).unwrap_or(false),
        country_code: v.get("countryCode").and_then(|c| c.as_str()).unwrap_or_default().to_string(),
    })
}

/// Parse a `DID_LOG_IN`-shaped notification payload.
pub fn parse(data: &str) -> Option<Identity> {
    let v: serde_json::Value = serde_json::from_str(data).ok()?;
    from_fields(&v)
}

/// Read the store back. Missing, malformed and future-schema all mean "nobody is
/// signed in"; a damaged file must not stop the client launching.
pub fn load(dir: &Path) -> Option<Identity> {
    load_from(secrets::active(), dir)
}

/// The same, against a named store rather than this instance's, so the tests
/// can exercise the parser without reaching into anybody's keyring.
fn load_from(store: Store, dir: &Path) -> Option<Identity> {
    let text = secrets::load(store, dir, KIND)?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    if v.get("schema").and_then(|s| s.as_u64()) != Some(SCHEMA) {
        return None;
    }
    from_fields(&v)
}

/// Write the store. See [`crate::secrets`] for where it ends up.
pub fn save(dir: &Path, id: &Identity) -> std::io::Result<()> {
    save_to(secrets::active(), dir, id)
}

fn save_to(store: Store, dir: &Path, id: &Identity) -> std::io::Result<()> {
    let body = serde_json::json!({
        "schema": SCHEMA,
        // A live account identity, possibly in a file people copy around.
        "warning": "a live Roblox identity; treat it as personal data and keep it out of any bug report",
        "userId": id.user_id,
        "username": id.username,
        "displayName": id.display_name,
        "membershipType": id.membership_type,
        "isUnder13": id.is_under13,
        "hasRobloxSubscription": id.has_subscription,
        "countryCode": id.country_code,
    });
    secrets::save(store, dir, KIND, &format!("{body}\n"))
}

/// Remove the store. Absent is success. [`crate::secrets::erase`] also
/// overwrites any plaintext fallback file, and may leave it empty.
fn erase_from(store: Store, dir: &Path) -> std::io::Result<()> {
    secrets::erase(store, dir, KIND)
}

/// Push an identity into the mirrors `native/android_classes.cpp` answers from.
fn publish(id: &Identity) {
    cordial_native::game_activity::identity_publish(
        id.user_id,
        &id.username,
        &id.display_name,
        id.membership_type,
        id.is_under13,
        id.has_subscription,
    );
}

/// The sink `native/android_classes.cpp` calls with a `DID_LOG_IN` payload. Writes
/// here, on the engine's thread, since none of it calls back into the engine and
/// an unwritten login is lost with the process.
///
/// # Safety
///
/// `data`, if non-null, must be a nul-terminated C string valid for the call.
pub unsafe extern "C" fn observe_login(data: *const std::ffi::c_char) {
    // SAFETY: the C side passes a nul-terminated buffer that outlives the call.
    if let Some(data) = unsafe { crate::ffi_util::borrow_request(data) } {
        login_notification(data);
    }
}

fn login_notification(data: &std::ffi::CStr) {
    // Before the identity gate: a link held for the sign-in (#151) needs to know
    // the shell signed in whether or not this module is keeping the identity.
    crate::deeplink::note_sign_in();
    if !enabled() {
        return;
    }
    let Ok(data) = data.to_str() else { return };

    let Some(id) = parse(data) else {
        // Said out loud, with a size rather than the payload. A notification
        // that arrived and did not parse is a different failure from one that
        // never arrived, and only one of them is Cordial's to fix.
        tracing::warn!(
            target: "identity",
            "[identity] a login notification of {} bytes did not carry a usable identity",
            data.len()
        );
        return;
    };

    {
        let Ok(mut current) = CURRENT.lock() else { return };
        *current = Some(id.clone());
    }
    publish(&id);
    crate::web_cookies::signed_in(id.user_id);
    // Or a web window opened in the next half minute would be given the login
    // from before this one.
    crate::cookies::mark_dirty();

    // Written even when unchanged: the store may have been removed since it was
    // read, and the log line shows the notification reached here.
    let dir = crate::profile::active();
    match save(&dir, &id) {
        Ok(()) => tracing::info!(
            target: "identity",
            "[identity] signed in; saved to {} (username {} bytes)",
            where_kept(),
            id.username().len()
        ),
        // Named at the moment it happens rather than left to be discovered next
        // launch: "you are still signed out tomorrow" is a surprise, and this
        // is the only place that knows why.
        // Under `secrets` too, for reports and the saved log, which leave this module's
        // lines out (ADR-101).
        Err(e) => {
            tracing::warn!(target: "identity", "[identity] the identity was not saved: {e}");
            tracing::warn!(target: "secrets", "the identity was not saved ({})", cause::of(&e.to_string()));
        }
    }
}

/// The sink called on `DID_LOG_OUT`. A stale identity after a logout would
/// present a signed-in shell for a cookie the server has invalidated.
pub extern "C" fn observe_logout() {
    if !enabled() {
        return;
    }
    let had = CURRENT.lock().map(|mut c| c.take().is_some()).unwrap_or(false);
    cordial_native::game_activity::identity_clear();
    if had {
        crate::web_cookies::forget();
    }
    forget_stored(had, crate::secrets::active(), &crate::profile::active());
}

/// The stored half of a sign-out. The engine also announces one when it starts with
/// no login, which is what a locked keyring or a missing Secret portal gives it. What
/// is stored then is only out of reach, and a marker would erase it at the next launch.
fn forget_stored(had: bool, store: Store, dir: &Path) {
    if !had {
        return;
    }
    match erase_from(store, dir) {
        Ok(()) => tracing::info!(target: "identity", "[identity] signed out; the saved identity is gone"),
        Err(e) => tracing::warn!(target: "identity", "[identity] could not remove the saved identity: {e}"),
    }
    if crate::cookies::enabled()
        && let Err(e) = crate::cookies::erase_from(store, dir, had)
    {
        tracing::warn!(target: "identity", "[identity] could not remove the saved cookies: {e}");
    }
}

/// Hand a saved identity to the mirrors, and say whether there was one.
///
/// **Must run before `StartAppParams` is built** (inside
/// `nativeAppBridgeV2StartAppWithParams`), which copies these fields once. It
/// touches only Cordial's framework layer, so it can run before the library is
/// loaded.
pub fn restore() -> bool {
    if !enabled() {
        tracing::info!(target: "identity", "[identity] off (CORDIAL_SKIP_IDENTITY); the mirrors will report nobody");
        return false;
    }
    let dir = crate::profile::active();
    let Some(id) = load(&dir) else { return false };
    publish(&id);
    tracing::debug!(
        target: "identity",
        "[identity] restored a signed-in user from {} (username {} bytes)",
        where_kept(),
        id.username().len()
    );
    if let Ok(mut current) = CURRENT.lock() {
        *current = Some(id);
    }
    true
}

/// `NativeSettingsInterface.nativeSetUserId(String)`: the engine's own copy.
///
/// **The mirrors alone are not enough**: without this call the engine reads a
/// real user from them and still lands on `Landing`. A `String`, not a number
/// (`docs/design/sign-in.md` §2.1). Does nothing until
/// `nativeAppBridgeV2InitWithParams` has run.
///
/// # Safety
///
/// `set_native` must be a live pointer to the exported `nativeSetUserId` of the
/// loaded `libroblox.so`, the contract
/// [`cordial_native::game_activity::call_static_strings`] documents.
pub unsafe fn push_user_id(set_native: *mut std::ffi::c_void) -> bool {
    let Some(id) = CURRENT.lock().ok().and_then(|c| c.clone()) else {
        return false;
    };
    // SAFETY: `set_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    match unsafe {
        cordial_native::game_activity::call_static_strings(
            set_native,
            "com/roblox/engine/jni/NativeSettingsInterface",
            &[&id.user_id.to_string()],
        )
    } {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(target: "identity", "[identity] nativeSetUserId failed: {e}");
            false
        }
    }
}

/// Install the sinks the notification handler reports through. Separate, so that
/// the control run differs only in whether anything is listening.
pub fn listen() {
    cordial_native::game_activity::identity_set_sinks(observe_login, observe_logout);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The name the file store uses, for the tests that look at the file.
    const FILE: &str = KIND.name();

    /// Pinned to the file store: a unit test must not touch a developer's real
    /// keyring. That path is tested in `secrets.rs`.
    fn save(dir: &Path, id: &Identity) -> std::io::Result<()> {
        save_to(Store::File, dir, id)
    }

    fn load(dir: &Path) -> Option<Identity> {
        load_from(Store::File, dir)
    }

    fn erase(dir: &Path) -> std::io::Result<()> {
        erase_from(Store::File, dir)
    }

    /// A payload of the shape the engine sends, with values that belong to
    /// nobody. **No real account's fields appear in this file or any other**,
    /// which is why the id is a small number no live account would have.
    const SAMPLE: &str = r#"{"username":"testuser","membershipType":2,"isUnder13":false,
        "hasRobloxSubscription":true,"countryCode":"AU","userId":12345,"displayName":"Test User"}"#;

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("cordial-identity-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn a_logout_with_nobody_signed_in_leaves_no_sign_out_behind() {
        let dir = scratch("nobody-out");
        forget_stored(false, Store::None, &dir);
        assert!(!dir.join(FILE).exists() && !dir.join("cookies").exists());
        forget_stored(true, Store::None, &dir);
        assert!(dir.join(FILE).exists() && dir.join("cookies").exists());
    }

    #[test]
    fn the_notification_the_engine_sends_yields_an_identity() {
        // The engine's field names; a wrong one parses as silently logged out.
        let id = parse(SAMPLE).expect("a real DID_LOG_IN payload must parse");
        assert_eq!(id.user_id(), 12345);
        assert_eq!(id.username(), "testuser");
        assert_eq!(id.display_name(), "Test User");
        assert_eq!(id.membership_type(), 2);
        assert!(!id.is_under13());
        assert!(id.has_subscription());
        assert_eq!(id.country_code(), "AU");
    }

    #[test]
    fn nobody_signed_in_is_not_an_identity() {
        // Persisted, "nobody" would come back on every launch as though it were
        // an account, and the restore would report success.
        assert!(parse(r#"{"userId":0,"username":""}"#).is_none());
        assert!(parse(r#"{"userId":0,"username":"someone"}"#).is_none());
        assert!(parse(r#"{"userId":12345,"username":""}"#).is_none());
        assert!(parse("not json at all").is_none());
        assert!(parse("{}").is_none());
    }

    #[test]
    fn an_identity_survives_the_round_trip() {
        // The whole bug in one assertion: what was captured at sign-in is what
        // the next launch answers the mirrors with.
        let dir = scratch("roundtrip");
        let id = parse(SAMPLE).unwrap();
        save(&dir, &id).unwrap();
        let read = load(&dir).expect("a saved identity must come back");
        assert_eq!(read, id);
    }

    #[test]
    fn a_saved_identity_is_not_readable_by_other_users() {
        // A username and a user id identify a person, and the profile
        // directory can be copied or synced by something that does not
        // preserve its mode. The file's own mode travels with it.
        let dir = scratch("perms");
        save(&dir, &parse(SAMPLE).unwrap()).unwrap();
        let mode = std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o177, 0, "an identity must not be readable by anyone else");
    }

    #[test]
    fn no_identity_saved_reads_as_signed_out_rather_than_as_a_failure() {
        let dir = scratch("absent");
        assert!(load(&dir).is_none());
        std::fs::write(dir.join(FILE), "not a store at all").unwrap();
        assert!(load(&dir).is_none());
        // A file from a schema this build does not know is refused whole. Half
        // an identity is a client claiming to be somebody it cannot
        // authenticate as.
        std::fs::write(dir.join(FILE), r#"{"schema":99,"userId":1,"username":"x"}"#).unwrap();
        assert!(load(&dir).is_none());
    }

    #[test]
    fn a_logout_leaves_nothing_behind() {
        // The failure this prevents: a signed-in shell for an account whose
        // cookie the server has already invalidated.
        let dir = scratch("erase");
        save(&dir, &parse(SAMPLE).unwrap()).unwrap();
        erase(&dir).unwrap();
        assert!(load(&dir).is_none());
        // Only the empty marker is left (`secrets::erase`).
        assert_eq!(std::fs::read(dir.join(FILE)).unwrap(), b"");
        // And erasing what is not there is success, not an error to report.
        assert!(erase(&dir).is_ok());
    }

    #[test]
    fn an_interrupted_write_cannot_leave_half_an_identity() {
        // Temp file plus rename, observed rather than assumed — the same
        // property the cookie store needs, which is why both go through one
        // writer.
        let dir = scratch("atomic");
        save(&dir, &parse(SAMPLE).unwrap()).unwrap();
        assert!(!dir.join(format!("{FILE}.new")).exists(), "the temp file must not survive");
    }

    #[test]
    fn an_identity_does_not_print_its_owner() {
        // The guard that matters most, because this type is one `{:?}` away
        // from putting a real person's username in a log.
        let id = parse(SAMPLE).unwrap();
        let shown = format!("{id:?}");
        assert!(!shown.contains("testuser"), "Debug must not reveal a username: {shown}");
        assert!(!shown.contains("Test User"), "nor a display name: {shown}");
        assert!(!shown.contains("12345"), "nor a user id: {shown}");
        assert!(shown.contains("8 bytes"), "but it must still be useful: {shown}");
    }
}
