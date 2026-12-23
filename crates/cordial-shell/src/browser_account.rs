//! Resolve a browser's account without replacing a saved profile's session.

mod profile;
mod ticket;
mod transport;

use std::path::Path;

use cordial_shell::secrets::Store;
pub(crate) use profile::ProfileMatch;
pub use ticket::LaunchTicket;
use transport::AccountId;
pub(crate) use transport::Playability;

/// An unreadable profile cannot establish an account match. Duplicate accounts
/// deliberately leave the choice to the user instead of choosing by directory order.
pub(crate) fn matching_profile(root: &Path, account: AccountId, store: Store) -> Option<ProfileMatch> {
    profile::matching_profile_with(profile::ProfileQuery { root, account, store }, transport::authenticated)
}

pub(crate) fn resolve(ticket: LaunchTicket) -> Option<ProfileMatch> {
    let account = transport::lookup(&ticket)?;
    matching_profile(&cordial_shell::profile::root(), account, store())
}

/// The user ID this profile is signed in as, or `None` when nobody is. Nothing is
/// sent. Blocking.
pub(crate) fn user(profile_dir: &Path) -> Option<u64> {
    profile::account(profile_dir, store()).map(|account| account.0.get())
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

/// Where this launcher's profiles keep their sign-ins. Asked every time: Settings
/// can change the answer while this process runs.
fn store() -> Store {
    cordial_shell::secrets::configured(&cordial_shell::profile::root().join("*/cookies"))
}

#[cfg(test)]
pub(crate) use profile::snapshot_for_test;

#[cfg(test)]
mod keyring_tests;
#[cfg(test)]
mod tests;
