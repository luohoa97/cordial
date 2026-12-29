//! Keeping a login that was made in the browser (ADR-089), in the form the
//! client saves its own.

use std::io::{Error, ErrorKind, Result};
use std::path::Path;

use super::keyring::{read_keyring_with, service, Answer, Ask};
use super::{
    attributes, erase_with, holds_session, owed, requested, save_with, sealed, settle_owed, snapshot_with, Kind,
    SnapshotRequest, Store,
};

const DOMAIN: &str = ".roblox.com";
const SESSION: &str = ".ROBLOSECURITY=";
/// The most of a signed-out jar worth keeping, as the launcher's own bound is.
const MAX_JAR: usize = 1024 * 1024;
/// Empty. Only its being there is read, by [`unused`].
const SIGNED_IN_HERE: &str = ".signed-in-here";

/// A session and whose it is. No `Debug`: the session is the whole account.
///
/// Only what Roblox said. The client also saves an age group, a country and a
/// membership, and writes them itself at its first launch with this login.
pub struct Login {
    /// The value of `.ROBLOSECURITY`, which the caller has checked is fit for a
    /// `Cookie:` header, so nothing in it needs escaping.
    pub session: String,
    pub user_id: u64,
    pub username: String,
    pub display_name: String,
}

/// Whether nobody is signed in on the profile at `dir`, for certain.
///
/// [`super::snapshot`] cannot say: it is `None` for a keyring that did not answer
/// as well, and a login written on its word would replace one. Here anything that
/// could not be looked at is "not certain".
pub fn signed_out(store: Store, dir: &Path) -> bool {
    signed_out_with(store, requested() == "file", dir, &service)
}

/// `files_wanted` is whether files are the choice rather than the fallback.
pub(super) fn signed_out_with(store: Store, files_wanted: bool, dir: &Path, ask: &dyn Fn(Ask) -> Answer) -> bool {
    // The macOS client keeps its own login in here, which nothing below can see,
    // and which the launcher leaves alone once it is there (`rosemary_login::seed`).
    if dir.join("rosemary/prefix").exists() {
        return false;
    }
    // Its login cannot be looked at, and a file would keep the next one in plaintext.
    if store == Store::File && !files_wanted && sealed::present(dir) {
        return false;
    }
    let saved = match std::fs::read(dir.join(Kind::Cookies.name())) {
        // A sign-out's marker, whatever the keyring still holds.
        Ok(body) if body.is_empty() => return true,
        Ok(body) => Some(body),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(_) => return false,
    };
    if saved.as_ref().is_some_and(|body| holds_session(Kind::Cookies, &String::from_utf8_lossy(body))) {
        return false;
    }
    match store {
        Store::None => false,
        Store::File if files_wanted => true,
        // The keyring is locked or absent, and a login may be in it. A file
        // written here would replace that one as soon as the keyring is back
        // (`adopt_file`), so only a profile nobody has used will do.
        Store::File => unused(dir),
        Store::Keyring if saved.is_none() && owed(dir, Kind::Cookies).exists() => true,
        Store::Keyring => match read_keyring_with(ask, &attributes(dir, Kind::Cookies)) {
            Ok(kept) => kept.is_none_or(|body| !holds_session(Kind::Cookies, &body)),
            Err(_) => false,
        },
    }
}

/// Whether a profile has nothing in it but the lock that claiming it makes.
fn unused(dir: &Path) -> bool {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => entries.all(|entry| entry.is_ok_and(|entry| entry.file_name() == ".lock")),
        Err(e) => e.kind() == ErrorKind::NotFound,
    }
}

/// Sign `login` in on the profile at `dir`, which must be signed out. The caller
/// holds the profile's claim, or a client could save its own over this one.
///
/// Both halves are read back before this is `Ok`, and neither is left behind when
/// it is not.
pub fn sign_in(store: Store, dir: &Path, login: &Login) -> Result<()> {
    sign_in_with(store, requested() == "file", dir, login, &service)
}

pub(super) fn sign_in_with(
    store: Store,
    files_wanted: bool,
    dir: &Path,
    login: &Login,
    ask: &dyn Fn(Ask) -> Answer,
) -> Result<()> {
    if !signed_out_with(store, files_wanted, dir, ask) {
        return Err(Error::new(ErrorKind::AlreadyExists, "somebody may already be signed in on this profile"));
    }
    // The next launch settles these, and would take this login for the deleted
    // profile's.
    for kind in [Kind::Identity, Kind::Cookies] {
        settle_owed(dir, kind);
    }
    // A keyring login leaves nothing in the profile. If no client ever started
    // there and the keyring were locked next time, it would pass for unused.
    let marker = dir.join(SIGNED_IN_HERE);
    let first = !marker.exists();
    if store == Store::Keyring {
        std::fs::write(&marker, "")?;
    }
    let kept = save_both(store, dir, login, ask);
    if kept.is_err() {
        let mut gone = true;
        for kind in [Kind::Cookies, Kind::Identity] {
            if let Err(e) = erase_with(store, dir, kind, ask) {
                gone = false;
                tracing::warn!(target: "secrets", "{}: half a sign-in could not be removed ({e})", kind.name());
            }
        }
        // Nothing was kept, so the profile is as unused as it was. With the marker
        // left, a second try while the keyring is locked would be refused.
        if store == Store::Keyring && first && gone {
            let _ = std::fs::remove_file(&marker);
        }
    }
    kept
}

/// The name first: without its session it is only a name.
fn save_both(store: Store, dir: &Path, login: &Login, ask: &dyn Fn(Ask) -> Answer) -> Result<()> {
    let identity = serde_json::json!({
        "schema": 1,
        "warning": "a live Roblox identity; treat it as personal data and keep it out of any bug report",
        "userId": login.user_id,
        "username": login.username,
        "displayName": login.display_name,
    });
    let request = SnapshotRequest { store, profile_dir: dir, kind: Kind::Cookies, max_bytes: MAX_JAR };
    let jar = snapshot_with(request, |attrs| read_keyring_with(ask, attrs)).unwrap_or_default();
    let cookies = with_session(&String::from_utf8_lossy(&jar), &login.session);
    for (kind, body) in [(Kind::Identity, format!("{identity}\n")), (Kind::Cookies, cookies)] {
        save_with(store, dir, kind, &body, ask)?;
        let request = SnapshotRequest { store, profile_dir: dir, kind, max_bytes: body.len() };
        if snapshot_with(request, |attrs| read_keyring_with(ask, attrs)).as_deref() != Some(body.as_bytes()) {
            return Err(Error::other("the sign-in could not be read back after saving it"));
        }
    }
    Ok(())
}

/// The signed-out jar `old` with `session` in it, as signing in to the client
/// would leave it: the cookies that name this device stay.
fn with_session(old: &str, session: &str) -> String {
    // One domain covers every host the client asks its jar about, and it saves the
    // rest itself. First, because the web window reads the first Roblox line.
    let mut ours = String::new();
    let mut others = String::new();
    for line in old.lines().filter(|line| !line.starts_with('#')) {
        match line.split_once('\t') {
            // The client drops a line with a tab in the jar, an old format.
            Some((DOMAIN, jar)) if !jar.contains("\\t") => {
                let kept = jar.split(';').map(str::trim).filter(|pair| !pair.is_empty() && !pair.starts_with(SESSION));
                kept.for_each(|pair| ours.extend([pair, "; "]));
            }
            Some((host, jar)) if host != DOMAIN && !jar.contains(SESSION) => others.extend([line, "\n"]),
            _ => {}
        }
    }
    let header = "# cordial cookie store v1 -- a live Roblox session. Treat it as a password.";
    format!("{header}\n{DOMAIN}\t{ours}{SESSION}{session}\n{others}")
}
