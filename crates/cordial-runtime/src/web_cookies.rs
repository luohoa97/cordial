//! Whose cookies the web windows hold, and keeping them between runs. The
//! windows share one jar (`cordial_window::webview`), and it must never pass
//! from one account to the next: a page would know both for the same visitor.
//!
//! They are kept where the login is, in [`crate::secrets`] and per profile, and
//! never with it: the window leaves out everything the engine owns
//! ([ADR-012](../../../docs/adr/ADR-012-profiles-and-instances.md)).
//!
//! **Nothing here logs a cookie or an account**, only sizes.

use std::path::Path;
use std::sync::Mutex;

use serde_json::{json, Value};

use crate::secrets::{self, Kind, Store};

const KIND: Kind = Kind::WebCookies;
const SCHEMA: u64 = 1;

/// The pages decide what is in it. Roblox's come to a few kilobytes.
const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Owner {
    /// Nobody has signed in since the jar was empty.
    Nobody,
    Account(i64),
    /// More than one account, or one that could not be named.
    Unknown,
}

impl Owner {
    /// Whose the jar is once `account` has signed in beside it. Signing in
    /// keeps the visitor, as a browser does.
    fn signed_in(self, account: i64) -> Owner {
        match self {
            Owner::Nobody => Owner::Account(account),
            Owner::Account(a) if a == account => self,
            _ => Owner::Unknown,
        }
    }

    /// Whether a window for `now` may use the jar.
    fn may_serve(self, now: Owner) -> bool {
        match now {
            Owner::Nobody => self == Owner::Nobody,
            Owner::Account(a) => self.signed_in(a) == now,
            Owner::Unknown => false,
        }
    }
}

struct Jar {
    owner: Owner,
    /// What the store holds, once this run has read or written it.
    stored: Option<String>,
}

/// Held across the store's calls too, so that a save and a sign-in cannot pass
/// each other.
static JAR: Mutex<Jar> = Mutex::new(Jar { owner: Owner::Nobody, stored: None });

impl Jar {
    fn read(&mut self, store: Store, dir: &Path) -> Option<(Owner, Value)> {
        let text = secrets::load(store, dir, KIND)?;
        let mut body: Value = serde_json::from_str(&text).ok()?;
        if body["schema"].as_u64() != Some(SCHEMA) {
            return None;
        }
        let owner = match &body["account"] {
            Value::Null => Owner::Nobody,
            account => Owner::Account(account.as_i64()?),
        };
        self.stored = Some(text);
        Some((owner, body["cookies"].take()))
    }

    fn write(&mut self, store: Store, dir: &Path, owner: Owner, cookies: &Value) {
        let account = match owner {
            Owner::Nobody => Value::Null,
            Owner::Account(account) => account.into(),
            Owner::Unknown => return,
        };
        let text = json!({ "schema": SCHEMA, "account": account, "cookies": cookies }).to_string();
        if self.stored.as_ref() == Some(&text) {
            return;
        }
        if text.len() > MAX_BYTES {
            // Nor the smaller jar from before, which the pages have changed since.
            tracing::warn!(target: "webview", "the web windows' cookies are not saved: {} bytes", text.len());
            self.erase(store, dir);
            return;
        }
        match secrets::save(store, dir, KIND, &text) {
            Ok(()) => {
                tracing::debug!(target: "webview", "saved the web windows' cookies, {} bytes", text.len());
                self.stored = Some(text);
            }
            Err(e) => tracing::warn!(target: "webview", "the web windows' cookies were not saved: {e}"),
        }
    }

    fn erase(&mut self, store: Store, dir: &Path) {
        self.stored = None;
        if let Err(e) = secrets::erase(store, dir, KIND) {
            tracing::warn!(target: "webview", "could not remove the web windows' cookies: {e}");
        }
    }

    /// What an earlier run saved, if it is this owner's. Anybody else's goes.
    fn load(&mut self, store: Store, dir: &Path) -> Option<String> {
        let (owner, cookies) = self.read(store, dir)?;
        if owner.may_serve(self.owner) {
            return Some(cookies.to_string());
        }
        self.erase(store, dir);
        None
    }

    /// The jar in memory and the one in the store can have different owners: no
    /// window need have been opened in this run.
    fn signed_in(&mut self, store: Store, dir: &Path, account: i64) {
        self.owner = self.owner.signed_in(account);
        let Some((owner, cookies)) = self.read(store, dir) else { return };
        match owner.signed_in(account) {
            Owner::Unknown => self.erase(store, dir),
            now => self.write(store, dir, now, &cookies),
        }
    }
}

/// Run `f` on the jar and this instance's store. Under `CORDIAL_SKIP_COOKIES`
/// the store is none at all, and the jar is still kept to one account.
fn with_jar<T>(f: impl FnOnce(&mut Jar, Store, &Path) -> T) -> Option<T> {
    let store = if crate::cookies::enabled() { secrets::active() } else { Store::None };
    let mut jar = JAR.lock().ok()?;
    Some(f(&mut jar, store, &crate::profile::active()))
}

/// An account signed in. Told here and not only at the next window, which may
/// open after it has signed out again.
pub fn signed_in(account: i64) {
    with_jar(|jar, store, dir| jar.signed_in(store, dir, account));
}

/// Nothing may be kept: the account signed out, or a page signed in by itself.
pub fn forget() {
    with_jar(|jar, store, dir| {
        jar.owner = Owner::Unknown;
        jar.erase(store, dir);
    });
}

/// A web window is opening, `with_login` when it is given the engine's login.
/// Returns whether the jar is not its to use, and takes it to be emptied if so.
pub fn belong_to_another(with_login: bool) -> bool {
    let now = match (with_login, crate::identity::current_user_id()) {
        (false, _) => Owner::Nobody,
        (true, Some(account)) => Owner::Account(account),
        (true, None) => Owner::Unknown,
    };
    with_jar(|jar, _, _| !std::mem::replace(&mut jar.owner, now).may_serve(now)).unwrap_or(true)
}

/// For a window with an empty jar, after [`belong_to_another`].
pub fn load() -> Option<String> {
    with_jar(|jar, store, dir| jar.load(store, dir)).flatten()
}

pub fn save(cookies: &str) {
    let Ok(cookies) = serde_json::from_str(cookies) else { return };
    with_jar(|jar, store, dir| jar.write(store, dir, jar.owner, &cookies));
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOKIES: &str = r#"[{"name":"visitor"}]"#;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("cordial-web-cookie-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// A run of the client on the file store, signed in as `owner` or not.
    fn run(owner: Owner) -> Jar {
        Jar { owner, stored: None }
    }

    fn save_as(owner: Owner, dir: &Path) {
        run(owner).write(Store::File, dir, owner, &serde_json::from_str(COOKIES).unwrap());
    }

    #[test]
    fn a_jar_never_passes_from_one_account_to_another() {
        use Owner::{Account, Nobody, Unknown};
        assert!(Nobody.may_serve(Nobody));
        assert!(Nobody.may_serve(Account(1)), "signing in keeps the visitor");
        assert!(Account(1).may_serve(Account(1)));
        assert!(!Account(1).may_serve(Account(2)), "another account");
        assert!(!Account(1).may_serve(Nobody), "signed out");
        // In and out again with no window in between.
        assert!(!Nobody.signed_in(1).may_serve(Nobody));
        assert!(!Nobody.signed_in(1).signed_in(2).may_serve(Account(2)));
        // A login without a name could be anybody's.
        assert!(!Unknown.may_serve(Unknown) && !Unknown.may_serve(Nobody) && !Nobody.may_serve(Unknown));
    }

    #[test]
    fn the_next_run_gets_the_cookies_and_another_account_erases_them() {
        let dir = scratch("runs");
        save_as(Owner::Account(1), &dir);
        assert_eq!(run(Owner::Account(1)).load(Store::File, &dir).as_deref(), Some(COOKIES));
        assert_eq!(run(Owner::Account(2)).load(Store::File, &dir), None);
        assert_eq!(run(Owner::Account(1)).load(Store::File, &dir), None, "and they are gone");
        save_as(Owner::Account(1), &dir);
        assert_eq!(run(Owner::Nobody).load(Store::File, &dir), None, "signed out");
        assert_eq!(run(Owner::Account(1)).load(Store::File, &dir), None);
    }

    #[test]
    fn signing_in_puts_a_name_on_what_a_signed_out_run_saved() {
        let dir = scratch("sign-in");
        save_as(Owner::Nobody, &dir);
        let mut jar = run(Owner::Nobody);
        jar.signed_in(Store::File, &dir, 1);
        // No window was opened while signed in, and the next run is signed out.
        assert_eq!(run(Owner::Nobody).load(Store::File, &dir), None);

        save_as(Owner::Account(1), &dir);
        jar.signed_in(Store::File, &dir, 1);
        assert_eq!(run(Owner::Account(1)).load(Store::File, &dir).as_deref(), Some(COOKIES));
        run(Owner::Nobody).signed_in(Store::File, &dir, 2);
        assert_eq!(run(Owner::Account(1)).load(Store::File, &dir), None, "another account's sign-in erases them");
    }

    #[test]
    fn one_profile_does_not_see_anothers() {
        let (a, b) = (scratch("profile-a"), scratch("profile-b"));
        save_as(Owner::Nobody, &a);
        assert_eq!(run(Owner::Nobody).load(Store::File, &b), None);
        assert_eq!(run(Owner::Nobody).load(Store::File, &a).as_deref(), Some(COOKIES));
    }

    #[test]
    fn a_jar_nobody_can_place_or_too_large_is_not_saved() {
        let dir = scratch("refused");
        save_as(Owner::Unknown, &dir);
        save_as(Owner::Nobody, &dir);
        run(Owner::Nobody).write(Store::File, &dir, Owner::Nobody, &json!(["x".repeat(MAX_BYTES)]));
        assert_eq!(run(Owner::Nobody).load(Store::File, &dir), None, "nor is the jar it grew out of kept");
    }
}
