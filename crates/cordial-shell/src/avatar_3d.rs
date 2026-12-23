//! The signed-in player's character for the launcher's 3D logo, from Roblox or
//! from the copy kept of it.

use std::path::Path;

use cordial_shell::character::{self, Avatar, Transport};
use cordial_shell::profile;
use cordial_update::http;

use crate::{browser_account, game_search};

/// `None` without an answer and a copy. A profile that requires a VPN asks for
/// nothing until its check passes (ADR-016), also not again after a wait. Blocking.
pub fn load(profile_dir: &Path, user: u64) -> Option<Avatar> {
    let may_ask = || game_search::may_ask(profile_dir);
    // Not even the copy is shown before that.
    if !may_ask() {
        return None;
    }
    let transport = Transport {
        public: &|url| may_ask().then(|| http::get_bytes(url).ok())?,
        signed_in: &|user| may_ask().then(|| browser_account::avatar_3d(profile_dir, user))?,
        wait: &std::thread::sleep,
    };
    let kept = profile::character_dir(profile_dir).join("avatar");
    character::read(&character::files(&kept, user, &transport)?)
}
