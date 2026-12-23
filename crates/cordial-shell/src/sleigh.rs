//! The sleigh over Frostbite's logo, with the player's own character in it.
//!
//! Players do not have Blender, so `tools/sleigh/render.sh` rendered it
//! beforehand in two layers. The character goes between them and the front one
//! hides its legs. It is drawn in 3D by a [`character::View`] of its own, or it is
//! Roblox's picture of the player, which is taken from higher up and faces the
//! viewer more than the sleigh does. The art is Cordial's own: nothing of
//! Roblox's is shipped.

use std::path::Path;

use cordial_shell::character;
use cordial_update::http;
use libadwaita::gtk::{self, gdk, glib, graphene, gsk};
use libadwaita::prelude::*;

use crate::game_search;

const LAYERS: [&[u8]; 3] =
    [include_bytes!("sleigh/back.png"), include_bytes!("sleigh/shade.png"), include_bytes!("sleigh/front.png")];

/// Height over width of the layers, and where the avatar picture goes in them,
/// from the `slot.json` they were rendered with.
const SHAPE: f32 = 320.0 / 660.0;
const SLOT: [f32; 4] = [0.5692, 0.0437, 0.4319, 0.8908];

/// Where it is on the logo, in parts of the logo's size: left, top and width. The
/// reindeer are ahead of the logo, and the rider is on its lower right.
const ON_LOGO: [f32; 3] = [-0.09, 0.515, 0.93];

pub struct Sleigh {
    layers: [gdk::Texture; 3],
    /// Roblox's picture of the player. The sleigh is empty until there is one.
    pub rider: Option<gdk::Texture>,
}

impl Sleigh {
    pub fn new() -> Result<Sleigh, glib::Error> {
        let [back, shade, front] = LAYERS.map(|png| gdk::Texture::from_bytes(&glib::Bytes::from_static(png)));
        Ok(Sleigh { layers: [back?, shade?, front?], rider: None })
    }

    /// What is behind the character, and the flat one unless it is there in 3D.
    pub fn draw_back(&self, snapshot: &gtk::Snapshot, whole: &graphene::Rect, solid: bool) {
        let [back, shade, _] = &self.layers;
        let rider = if solid { Some((shade, *whole)) } else { self.rider.as_ref().map(|r| (r, within(whole, SLOT))) };
        for (layer, at) in [(back, *whole)].into_iter().chain(rider) {
            snapshot.append_scaled_texture(layer, gsk::ScalingFilter::Trilinear, &at);
        }
    }

    pub fn draw_front(&self, snapshot: &gtk::Snapshot, whole: &graphene::Rect) {
        snapshot.append_scaled_texture(&self.layers[2], gsk::ScalingFilter::Trilinear, whole);
    }
}

/// Where the layers go, with the logo at `logo`.
pub fn on_logo(logo: &graphene::Rect) -> graphene::Rect {
    let [left, top, width] = ON_LOGO;
    within(logo, [left, top, width, width * SHAPE])
}

fn within(whole: &graphene::Rect, [x, y, w, h]: [f32; 4]) -> graphene::Rect {
    let (width, height) = (whole.width(), whole.height());
    graphene::Rect::new(whole.x() + x * width, whole.y() + y * height, w * width, h * height)
}

/// Roblox's picture of `user`, or `None`. Asked for without the account: these
/// pictures are public. A profile that requires a VPN asks for nothing until its
/// check passes (ADR-016), also not again after a wait. Blocking.
pub fn rider(profile_dir: &Path, user: u64) -> Option<gdk::Texture> {
    let public = |url: &str| game_search::may_ask(profile_dir).then(|| http::get_bytes(url).ok())?;
    game_search::avatar(&character::picture(user, &public, &std::thread::sleep)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layers_are_pictures_of_one_shape() {
        for layer in Sleigh::new().unwrap().layers {
            assert_eq!(layer.height() as f32 / layer.width() as f32, SHAPE);
        }
        // The one the character in 3D is drawn for.
        let [_, _, width, height] = character::SLEIGH;
        assert_eq!((height / width) as f32, SHAPE);
    }
}
