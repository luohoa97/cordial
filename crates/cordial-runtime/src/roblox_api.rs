//! Turning Roblox ids into the name and pictures a presence needs.
//!
//! Discord wants an image URL, and only Roblox can turn an asset or universe id
//! into one. The endpoints and query strings are Bloxstrap's (MIT, Bloxstrap
//! Labs), shape only. Each request asks Roblox about a place already joined, and
//! only while a presence plugin runs in a game.
//!
//! **Everything fails soft**: `None` on any failure, said once.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cordial_update::Unreachable;

/// What the games API says about an experience.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameDetails {
    pub name: String,
    pub creator: String,
    /// The place the game starts in.
    pub root_place: Option<u64>,
}

/// Resolved answers, kept for the life of the process, since the presence
/// heartbeat would otherwise re-resolve them constantly. Negative answers too; a
/// request that got no answer is retried after [`RETRY_AFTER`].
static CACHE: Mutex<Option<Caches>> = Mutex::new(None);

#[derive(Default)]
struct Caches {
    assets: Cache<String, String>,
    icons: Cache<u64, String>,
    details: Cache<u64, GameDetails>,
}

/// What Roblox said about each id, and until when: `None` is for good.
type Cache<K, V> = HashMap<K, (Option<V>, Option<Instant>)>;

/// At most one request for an id in this time, however often a game asks: it can
/// send a new presence, and with it a lookup, many times a minute.
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// Roblox gave no answer about the id: the network, an outage, a rate limit, a
/// picture that is not rendered yet.
struct NoAnswer;

fn with_cache<T>(f: impl FnOnce(&mut Caches) -> T) -> T {
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Caches::default))
}

/// What is known about `key` at `now`, or else what `ask` finds out.
fn cached<K: Eq + Hash + Clone, V: Clone>(
    cache: fn(&mut Caches) -> &mut Cache<K, V>,
    key: K,
    now: Instant,
    ask: impl FnOnce() -> Result<Option<V>, NoAnswer>,
) -> Option<V> {
    let known = with_cache(|c| {
        let known = cache(c).get(&key).filter(|(_, until)| until.is_none_or(|until| now < until)).cloned();
        if known.is_none() {
            // Before the request and not after it: a silent one takes twenty
            // seconds, and everyone who asks meanwhile would send another.
            cache(c).insert(key.clone(), (None, Some(now + RETRY_AFTER)));
        }
        known
    });
    if let Some((answer, _)) = known {
        return answer;
    }
    let answer = ask().ok()?;
    with_cache(|c| cache(c).insert(key, (answer.clone(), None)));
    answer
}

/// The CDN URL for one Roblox asset id.
///
/// `roblox.com/asset-thumbnail/image` returns 404, and Discord accepting a URL
/// proves nothing since it does not fetch it: check with `curl`.
pub fn asset_image_url(asset_id: &str) -> Option<String> {
    if asset_id.is_empty() || !asset_id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let url = format!(
        "https://thumbnails.roblox.com/v1/assets?assetIds={asset_id}\
         &size=420x420&format=Png&isCircular=false"
    );
    cached(|c| &mut c.assets, asset_id.to_string(), Instant::now(), || first_image_url(&url, "asset"))
}

/// The experience's own icon. `returnPolicy=PlaceHolder` gives a picture even
/// while a new game's icon is moderating.
pub fn game_icon_url(universe_id: u64) -> Option<String> {
    let url = format!(
        "https://thumbnails.roblox.com/v1/games/icons?universeIds={universe_id}\
         &returnPolicy=PlaceHolder&size=512x512&format=Png&isCircular=false"
    );
    cached(|c| &mut c.icons, universe_id, Instant::now(), || first_image_url(&url, "game icon"))
}

/// The experience's name and who made it.
pub fn game_details(universe_id: u64) -> Option<GameDetails> {
    let url = format!("https://games.roblox.com/v1/games?universeIds={universe_id}");
    cached(
        |c| &mut c.details,
        universe_id,
        Instant::now(),
        || {
            Ok(fetch_json(&url, "game details")?.and_then(|v| {
                let entry = v.get("data")?.as_array()?.first()?;
                Some(GameDetails {
                    name: entry.get("name")?.as_str()?.to_string(),
                    creator: entry
                        .get("creator")
                        .and_then(|c| c.get("name"))
                        .and_then(|n| n.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    root_place: entry.get("rootPlaceId").and_then(|id| id.as_u64()),
                })
            }))
        },
    )
}

/// Both thumbnail endpoints answer the same envelope: `data[0].imageUrl`, with
/// a `state` that is `Completed` only when there is really a picture.
fn first_image_url(url: &str, what: &str) -> Result<Option<String>, NoAnswer> {
    fetch_json(url, what)?.map_or(Ok(None), |value| image_in(&value))
}

fn image_in(value: &serde_json::Value) -> Result<Option<String>, NoAnswer> {
    let entry = &value["data"][0];
    // A thumbnail that is still rendering or was moderated answers with a
    // state and no usable URL. Taking the URL regardless is how you end up
    // publishing an empty string as an image.
    match entry["state"].as_str() {
        Some("Completed") => Ok(entry["imageUrl"].as_str().filter(|image| !image.is_empty()).map(str::to_string)),
        Some("Pending" | "TemporarilyUnavailable" | "Error") => Err(NoAnswer),
        _ => Ok(None),
    }
}

/// Fetched with `cordial_update::http`, for its timeouts and host-locked
/// redirects. Call off the poll thread: the worst case is 20 s. `Ok(None)` is
/// Roblox refusing the id.
fn fetch_json(url: &str, what: &str) -> Result<Option<serde_json::Value>, NoAnswer> {
    cordial_update::http::get_json(url).map(Some).or_else(|e| {
        tracing::warn!(target: "presence", "could not look up the {what}: {e}");
        match e {
            Unreachable::Status { status: 400 | 404, .. } => Ok(None),
            _ => Err(NoAnswer),
        }
    })
}

/// Cordial's key for an asset's picture, prefixed so it cannot collide with a
/// universe id.
pub fn asset_key(asset_id: &str) -> String {
    format!("a{asset_id}")
}

/// Cordial's key for an experience's own icon.
pub fn universe_key(universe_id: u64) -> String {
    format!("u{universe_id}")
}

/// Resolve an experience's name, creator and icon, and register the icon.
///
/// **Blocking**: `game_log` spawns a thread for it.
pub fn resolve_game(universe_id: u64) -> Option<GameDetails> {
    if let Some(icon) = game_icon_url(universe_id) {
        cordial_plugins::presence::remember_image(&universe_key(universe_id), &icon);
    }
    game_details(universe_id)
}

/// Resolve one asset a game asked for, and register it.
pub fn resolve_asset(asset_id: &str) {
    if let Some(url) = asset_image_url(asset_id) {
        cordial_plugins::presence::remember_image(&asset_key(asset_id), &url);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An asset id is validated before it becomes part of a URL, so a
    /// malformed one costs no request at all.
    #[test]
    fn a_non_numeric_asset_id_is_not_even_looked_up() {
        assert_eq!(asset_image_url(""), None);
        assert_eq!(asset_image_url("../../etc"), None);
        assert_eq!(asset_image_url("1 OR 1"), None);
    }

    #[test]
    fn a_failed_lookup_is_tried_again_after_a_while_and_an_answer_is_kept() {
        let start = Instant::now();
        let later = start + RETRY_AFTER;
        let ask = |key, now, answer: Result<Option<&str>, NoAnswer>| {
            let mut asked = false;
            let got = cached(
                |c| &mut c.icons,
                key,
                now,
                || {
                    asked = true;
                    answer.map(|url| url.map(str::to_string))
                },
            );
            (got, asked)
        };
        let found = Some("url".to_string());

        assert_eq!(ask(1, start, Err(NoAnswer)), (None, true));
        assert_eq!(ask(1, start + RETRY_AFTER / 2, Ok(Some("url"))), (None, false), "one request a minute");
        assert_eq!(ask(1, later, Ok(Some("url"))), (found.clone(), true));
        assert_eq!(ask(1, later + RETRY_AFTER * 9, Err(NoAnswer)), (found, false));

        assert_eq!(ask(2, start, Ok(None)), (None, true));
        assert_eq!(ask(2, later, Ok(Some("url"))), (None, false), "Roblox has none, and said so");
    }

    #[test]
    fn a_picture_that_is_not_ready_is_not_a_picture_there_is_none_of() {
        let image = |state| image_in(&serde_json::json!({"data": [{"state": state, "imageUrl": "url"}]})).ok();
        assert_eq!(image("Completed"), Some(Some("url".to_string())));
        assert_eq!(image("Pending"), None);
        assert_eq!(image("Blocked"), Some(None));
    }
}
