//! The signed-in player's character for the launcher's 3D logo, from Roblox or
//! from the copy kept of it.

use std::path::Path;

use cordial_shell::character::{self, Avatar, Transport};
use cordial_shell::profile;
use cordial_update::http;

use crate::browser_account;

/// `user` is who [`sleigh::user`](crate::sleigh::user) says is signed in, which is
/// also the VPN check (ADR-016). `None` without an answer and a copy. Blocking.
pub fn load(profile_dir: &Path, user: u64) -> Option<Avatar> {
    let transport = Transport {
        public: &|url| http::get_bytes(url).ok(),
        signed_in: &|user| browser_account::avatar_3d(profile_dir, user),
        wait: &std::thread::sleep,
    };
    let kept = profile::character_dir(profile_dir).join("avatar");
    character::read(&character::files(&kept, user, &transport)?)
}
