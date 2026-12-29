//! Resolve a browser's account without replacing a saved profile's session, and
//! offer to sign it in where nobody is (ADR-089).

mod offer;
mod profile;
mod ticket;
mod transport;

use std::path::Path;

use cordial_shell::secrets::Store;
pub(crate) use offer::Offer;
pub(crate) use profile::ProfileMatch;
pub use ticket::LaunchTicket;
use transport::AccountId;
pub(crate) use transport::Playability;

/// An unreadable profile cannot establish an account match. Duplicate accounts
/// deliberately leave the choice to the user instead of choosing by directory order.
pub(crate) fn matching_profile(root: &Path, account: AccountId, store: Store) -> Option<ProfileMatch> {
    profile::matching_profile_with(profile::ProfileQuery { root, account, store }, transport::authenticated)
}

/// What a browser's ticket leads to.
pub(crate) enum Resolved {
    /// The one profile that this account is signed in on.
    Match(ProfileMatch),
    /// No profile is signed in as this account. Nothing is kept unless the user
    /// accepts it.
    SignIn(Offer),
}

/// `None` leaves the choice to the user, as when Roblox would not say whose ticket
/// it is. `selected` is the profile the launcher shows. Blocking.
pub(crate) fn resolve(ticket: LaunchTicket, selected: &str) -> Option<Resolved> {
    let found = transport::redeem(&ticket)?;
    let store = store();
    match matching_profile(&cordial_shell::profile::root(), found.user.id, store) {
        Some(matched) => Some(Resolved::Match(matched)),
        None => Offer::new(found, selected, store).map(Resolved::SignIn),
    }
}

/// Whether a browser's ticket is looked at. `0` restores choosing by hand.
pub(crate) fn enabled() -> bool {
    std::env::var("CORDIAL_BROWSER_ACCOUNT_ROUTING").as_deref() != Ok("0")
}

/// The user ID this profile is signed in as, or `None` when nobody is. Nothing is
/// sent. Blocking.
pub(crate) fn user(profile_dir: &Path) -> Option<u64> {
    profile::account(profile_dir, store()).map(|account| account.0.get())
}

/// Whether nobody is signed in on this profile, for certain: unlike no [`user`],
/// which is also what a keyring that did not answer gives. Blocking.
pub(crate) fn signed_out(profile_dir: &Path) -> bool {
    cordial_shell::secrets::signed_out(store(), profile_dir)
}

/// Whether this profile's account can play `universes`, or `None`: signed out, or
/// Roblox did not say. Blocking, and the caller checks the profile's VPN first
/// (ADR-016).
pub(crate) fn playability(profile_dir: &Path, universes: &[u64]) -> Option<Vec<Playability>> {
    transport::playability(&profile::session(profile_dir, store())?, universes)
}

/// Roblox's answer about where the 3D files of `user`'s character are, which it
/// gives only to somebody signed in. Blocking, and the caller checks the
/// profile's VPN first (ADR-016).
pub(crate) fn avatar_3d(profile_dir: &Path, user: u64) -> Option<Vec<u8>> {
    transport::avatar_3d(&profile::session(profile_dir, store())?, user)
}

/// The server of `place` with the lowest ping for this profile's account, or
/// `None`: signed out, or Roblox did not say. Blocking, and the caller checks the
/// profile's VPN first (ADR-016).
pub(crate) fn lowest_ping(profile_dir: &Path, place: u64) -> Option<String> {
    transport::lowest_ping(&profile::session(profile_dir, store())?, place)
}

/// Where this launcher's profiles keep their sign-ins. Asked every time: Settings
/// can change the answer while this process runs.
fn store() -> Store {
    cordial_shell::secrets::configured(&cordial_shell::profile::root().join("*/cookies"))
}

#[cfg(test)]
pub(crate) use offer::for_test as offer_for_test;

#[cfg(test)]
mod keyring_tests;
#[cfg(test)]
mod offer_tests;
#[cfg(test)]
mod tests;
