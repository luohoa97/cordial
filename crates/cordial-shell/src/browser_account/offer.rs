//! An account that the browser is signed in as and no profile is, and where it
//! would go. Nothing is written before [`Offer::accept`], which only the user's
//! answer calls: any web page can open a link with somebody's ticket in it
//! (ADR-089).

use super::transport::{AccountId, Redeemed};
use cordial_shell::profile;
use cordial_shell::secrets::{self, Login, Store};

/// Longer than any Roblox username, which stops at 20.
const MAX_NAME: usize = 50;

pub(crate) struct Offer {
    store: Store,
    login: Login,
    profile: String,
    new: bool,
}

impl Offer {
    /// `None` when there is nowhere to keep the login, or when a profile already
    /// belongs to this account and is not certainly signed out: its session may
    /// only have failed to be checked, and a second profile would be no answer.
    pub(super) fn new(found: Redeemed, selected: &str, store: Store) -> Option<Offer> {
        let Redeemed { session, user } = found;
        // It is what the user decides by, so it may not hold anything that could
        // pass for more of the question.
        let readable = (1..=MAX_NAME).contains(&user.name.len()) && user.name.bytes().all(|b| b.is_ascii_graphic());
        if store == Store::None || !readable {
            return None;
        }
        let signed_out = |name: &str| profile::dir(name).is_ok_and(|dir| secrets::signed_out(store, &dir));
        let profiles = profile::list();
        let theirs: Vec<&String> = profiles.iter().filter(|name| belongs_to(name, user.id, store)).collect();
        if !theirs.iter().all(|name| signed_out(name)) {
            return None;
        }
        let free = |name: &String| !profiles.contains(name) && signed_out(name);
        let profile = theirs
            .first()
            .map(|name| name.to_string())
            .or_else(|| signed_out(selected).then(|| selected.to_string()))
            .or_else(|| names_for(&user.name).find(free))?;
        let login = Login {
            session: session.value().to_string(),
            user_id: user.id.0.get(),
            username: user.name,
            display_name: user.display_name,
        };
        Some(Offer { store, login, new: !profiles.contains(&profile), profile })
    }

    pub(crate) fn username(&self) -> &str {
        &self.login.username
    }

    /// The profile it would be signed in on.
    pub(crate) fn profile(&self) -> &str {
        &self.profile
    }

    /// Whether that profile is still to be made.
    pub(crate) const fn is_new(&self) -> bool {
        self.new
    }

    /// Sign the account in, and return what a launch checks the profile by. Under
    /// the profile's claim: a client that is still open would save its own cookies
    /// over these. Blocking.
    pub(crate) fn accept(&self) -> Result<super::ProfileMatch, profile::Error> {
        let claim = profile::acquire(&self.profile)?;
        let dir = claim.profile_dir();
        secrets::sign_in(self.store, dir, &self.login).map_err(|e| profile::Error::Unusable(e.to_string()))?;
        super::ProfileMatch::read(&self.profile, dir, self.store)
            .ok_or_else(|| profile::Error::Unusable("the sign-in could not be read back after saving it".into()))
    }
}

fn belongs_to(name: &str, account: AccountId, store: Store) -> bool {
    profile::dir(name).is_ok_and(|dir| super::profile::account(&dir, store) == Some(account))
}

/// Names for a new profile, after the user it is for.
fn names_for(username: &str) -> impl Iterator<Item = String> {
    let name: String = username.chars().filter(|c| profile::is_valid_name(c.encode_utf8(&mut [0; 4]))).collect();
    (1..20).map(move |n| if n == 1 { name.clone() } else { format!("{name}-{n}") })
}

/// An offer of an account that does not exist, by the way a real one is made.
#[cfg(test)]
pub(crate) fn for_test(id: u64, name: &str, selected: &str, store: Store) -> Option<Offer> {
    let user = serde_json::from_value(serde_json::json!({"id": id, "name": name, "displayName": "Fake"})).unwrap();
    let session = super::transport::SessionCookie::from_value(&format!("SESSION-{id}")).unwrap();
    Offer::new(Redeemed { session, user }, selected, store)
}
