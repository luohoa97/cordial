//! The sleigh over Frostbite's logo, with the player's own character in it.
//!
//! Players do not have Blender, so `tools/sleigh/render.sh` rendered it
//! beforehand in two layers. Roblox's picture of the player goes between them
//! and the front one hides its legs. The picture is taken from higher up and
//! faces the viewer more than the sleigh does, which a flat picture cannot
//! follow. The art is Cordial's own: nothing of Roblox's is shipped.

use std::path::Path;
use std::time::Duration;

use cordial_shell::secrets::{self, Kind, SnapshotRequest};
use cordial_update::http;
use libadwaita::gtk::{self, gdk, glib, graphene, gsk};
use libadwaita::prelude::*;

use crate::{browser_account, game_search};

const LAYERS: [&[u8]; 3] =
    [include_bytes!("sleigh/back.png"), include_bytes!("sleigh/santa.png"), include_bytes!("sleigh/front.png")];

/// Height over width of the layers, and where the avatar picture goes in them,
/// from the `slot.json` they were rendered with.
const SHAPE: f32 = 320.0 / 660.0;
const SLOT: [f32; 4] = [0.5692, 0.0437, 0.4319, 0.8908];

/// Where it is on the logo, in parts of the logo's size: left, top and width.
/// The reindeer are ahead of the logo, under the cards and beside the title:
/// `place.json` over the logo's place in a page of 1024 by 754.
const ON_LOGO: [f32; 3] = [-26.0 / 1080.0, 418.0 / 1080.0, 660.0 / 1080.0];
/// How much of the logo has to be in the window, or the rider would be cut off.
const LEAST: f32 = 0.55;
/// Where the title ends, with a gap. It keeps its size in a small window, where
/// the first reindeer had its nose in it.
const TITLE: f32 = 337.0;
/// Where the first reindeer's nose and the sleigh's back are in the layers.
const ART: [f32; 2] = [46.0 / 660.0, 642.0 / 660.0];

pub struct Sleigh {
    layers: [gdk::Texture; 3],
    /// Santa rides until there is one.
    pub rider: Option<gdk::Texture>,
}

impl Sleigh {
    pub fn new() -> Result<Sleigh, glib::Error> {
        let [back, santa, front] = LAYERS.map(|png| gdk::Texture::from_bytes(&glib::Bytes::from_static(png)));
        Ok(Sleigh { layers: [back?, santa?, front?], rider: None })
    }

    /// `logo` is where the logo is now, `closed` its left edge with the bar
    /// closed. The sleigh moves away with the logo when the bar opens.
    pub fn draw(&self, snapshot: &gtk::Snapshot, logo: &graphene::Rect, closed: f32, page: f32) {
        let Some((left, width)) = place(closed, logo.width(), page) else { return };
        let x = logo.x() - closed + left;
        // A smaller one keeps its runners where they were.
        let foot = logo.y() + (ON_LOGO[1] + ON_LOGO[2] * SHAPE) * logo.height();
        let whole = graphene::Rect::new(x, foot - width * SHAPE, width, width * SHAPE);
        let [back, santa, front] = &self.layers;
        let (rider, seat) = match &self.rider {
            Some(rider) => (rider, within(&whole, SLOT)),
            None => (santa, whole),
        };
        for (layer, at) in [(back, &whole), (rider, &seat), (front, &whole)] {
            snapshot.append_scaled_texture(layer, gsk::ScalingFilter::Trilinear, at);
        }
    }
}

/// Its left edge and width with the bar closed, or `None` in a window too
/// narrow for it, where it would be behind the cards or without its rider.
fn place(logo: f32, size: f32, page: f32) -> Option<(f32, f32)> {
    let seen = page.min(logo + size) - logo.max(0.0);
    if seen < LEAST * size {
        return None;
    }
    let width = ON_LOGO[2] * size;
    // Right to left the logo starts outside the page, and the title is on the
    // other side of the sleigh.
    if logo < 0.0 {
        return Some((0.0, width.min((page - TITLE) / ART[1])));
    }
    let right = logo + ON_LOGO[0] * size + width;
    let width = width.min((right - TITLE) / (1.0 - ART[0]));
    Some((right - width, width))
}

fn within(whole: &graphene::Rect, [x, y, w, h]: [f32; 4]) -> graphene::Rect {
    let (width, height) = (whole.width(), whole.height());
    graphene::Rect::new(whole.x() + x * width, whole.y() + y * height, w * width, h * height)
}

/// Whose character to ask Roblox for, or `None` when nobody is signed in on this
/// profile or it may not ask now: one that requires a VPN asks for nothing until
/// its check passes (ADR-016). Blocking.
pub fn user(profile_dir: &Path) -> Option<u64> {
    if !game_search::allowed(profile_dir) {
        return None;
    }
    let identity = secrets::snapshot(SnapshotRequest {
        store: browser_account::store(),
        profile_dir,
        kind: Kind::Identity,
        max_bytes: 16 * 1024,
    })?;
    user_id(&identity)
}

/// Roblox's picture of [`user`], or `None`. Asked for without the account: these
/// pictures are public. Blocking.
pub fn rider(user: u64) -> Option<gdk::Texture> {
    let asked = format!(
        "https://thumbnails.roblox.com/v1/users/avatar?userIds={user}&size=720x720&format=Png&isCircular=false"
    );
    let mut answer = http::get_json(&asked).ok()?;
    // Roblox draws the picture of a changed avatar when somebody asks for it.
    // Asked only once, that player had Santa until the launcher started again.
    for wait in [2, 4, 8] {
        if !pending(&answer) {
            break;
        }
        std::thread::sleep(Duration::from_secs(wait));
        answer = http::get_json(&asked).ok()?;
    }
    let png = http::get_bytes(&game_search::icon_url(&answer, user)?).ok()?;
    gdk::Texture::from_bytes(&glib::Bytes::from_owned(png)).ok()
}

fn pending(answer: &serde_json::Value) -> bool {
    answer["data"][0]["state"] == "Pending"
}

fn user_id(identity: &[u8]) -> Option<u64> {
    let identity: serde_json::Value = serde_json::from_slice(identity).ok()?;
    identity["userId"].as_u64().filter(|&id| id > 0 && identity["schema"] == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layers_are_pictures_of_one_shape() {
        for layer in Sleigh::new().unwrap().layers {
            assert_eq!(layer.height() as f32 / layer.width() as f32, SHAPE);
        }
    }

    #[test]
    fn it_is_there_only_when_the_rider_fits() {
        // The designed size, then right to left, where the logo starts far
        // outside the page, then a narrow window.
        assert_eq!(place(390.0, 1080.0, 1024.0).map(|(x, w)| (x.round(), w.round())), Some((364.0, 660.0)));
        assert_eq!(place(-446.0, 1080.0, 1024.0).map(|(x, w)| (x, w.round())), Some((0.0, 660.0)));
        assert_eq!(place(260.0, 756.0, 560.0), None);
    }

    #[test]
    fn it_leaves_the_title_alone_in_a_small_window() {
        // 820 wide and 633 under the header bar, both ways round.
        let size = 1080.0 * 633.0 / 754.0;
        let (left, width) = place(288.0, size, 820.0).unwrap();
        assert!(left + ART[0] * width >= TITLE - 0.01);
        assert!(width > 0.9 * ON_LOGO[2] * size, "{width}");
        let (left, width) = place(820.0 - 288.0 - size, size, 820.0).unwrap();
        assert!(left + ART[1] * width <= 820.0 - TITLE + 0.01);
    }

    #[test]
    fn only_a_picture_in_the_making_is_asked_for_again() {
        let answer = |state| serde_json::json!({ "data": [{ "targetId": 156, "state": state, "imageUrl": "" }] });
        assert!(pending(&answer("Pending")));
        assert!(!pending(&answer("Completed")));
        assert!(!pending(&answer("Blocked")));
        assert!(!pending(&serde_json::json!({ "data": [] })));
    }

    #[test]
    fn only_a_signed_in_user_has_a_picture() {
        assert_eq!(user_id(br#"{"schema":1,"userId":156}"#), Some(156));
        for none in [&br#"{"schema":1,"userId":-1}"#[..], br#"{"schema":9,"userId":156}"#, b"{}", b""] {
            assert_eq!(user_id(none), None);
        }
    }
}
