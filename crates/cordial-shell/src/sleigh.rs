//! The snow on Frostbite's logo, and the sleigh over it with the player's character.
//! Rendered beforehand by `tools/sleigh/render.sh`, the sleigh in two layers, so the front
//! one hides the character's legs; the character is a [`character::View`] in
//! 3D, or Roblox's picture of the player. The art is Cordial's own: nothing of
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

/// The snow lying on the logo with its shadow, and where that is on it: the canvas in
/// `tools/sleigh/snow.py`.
const SNOW: &[u8] = include_bytes!("sleigh/snow.png");
const SNOW_ON_LOGO: [f32; 4] = [30.0 / 1080.0, -56.0 / 1080.0, 1040.0 / 1080.0, 860.0 / 1080.0];

pub struct Sleigh {
    layers: [gdk::Texture; 3],
    snow: gdk::Texture,
    /// Roblox's picture of the player. The sleigh is empty until there is one.
    pub rider: Option<gdk::Texture>,
}

impl Sleigh {
    pub fn new() -> Result<Sleigh, glib::Error> {
        let [back, shade, front] = LAYERS.map(|png| gdk::Texture::from_bytes(&glib::Bytes::from_static(png)));
        let snow = gdk::Texture::from_bytes(&glib::Bytes::from_static(SNOW))?;
        Ok(Sleigh { layers: [back?, shade?, front?], snow, rider: None })
    }

    /// On the logo, under the sleigh.
    pub fn draw_snow(&self, snapshot: &gtk::Snapshot, logo: &graphene::Rect) {
        snapshot.append_scaled_texture(&self.snow, gsk::ScalingFilter::Trilinear, &within(logo, SNOW_ON_LOGO));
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
        let Sleigh { layers, snow, .. } = Sleigh::new().unwrap();
        for layer in layers {
            assert_eq!(layer.height() as f32 / layer.width() as f32, SHAPE);
        }
        let [_, _, across, down] = SNOW_ON_LOGO;
        assert!((snow.height() as f32 / snow.width() as f32 - down / across).abs() < 1e-6);
        // The one the character in 3D is drawn for.
        let [_, _, width, height] = character::SLEIGH;
        assert_eq!((height / width) as f32, SHAPE);
    }
}
