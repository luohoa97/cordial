//! Looking games up by name for the launcher's bar.
//!
//! **Roblox's search endpoint is undocumented**, so everything here may stop
//! answering one day. A link and a place ID are read by `deep_link` without any
//! of it and must keep working when it does (ADR-082).
//!
//! Blocking throughout: call it from a worker.

use std::path::Path;

use cordial_shell::network;
use cordial_update::{http, url_policy, Unreachable};
use libadwaita::gtk::{gdk, glib};
use serde_json::Value;

/// As many as the page has room for at its designed size.
const MOST: usize = 6;

#[derive(Debug, Clone, PartialEq)]
pub struct Game {
    pub universe: u64,
    pub place: u64,
    pub name: String,
    pub players: u64,
    /// Percent, once anybody has voted.
    pub liked: Option<u64>,
    /// The search says it for the first game or so. Empty for the others until
    /// [`decorate`], which is a second request.
    pub creator: String,
    pub verified: bool,
    pub icon: Option<gdk::Texture>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    /// The profile requires a VPN and its check did not pass (ADR-016).
    Vpn,
    NoAnswer,
}

/// Whether this profile may ask Roblox for anything now (ADR-016). One that
/// requires a VPN also gets new connections, since the ones there may have been
/// opened by another profile before the VPN was up.
pub fn allowed(profile_dir: &Path) -> bool {
    let allowed = network::ensure_launchable(profile_dir).is_ok();
    if allowed && network::load(profile_dir).mode == network::Mode::VpnRequired {
        http::forget_connections();
    }
    allowed
}

/// The games Roblox lists for `query`, without their creators and icons.
///
/// The query goes in the log no more than a pasted link does: an [`Unreachable`]
/// prints the address it failed on, which has the query in it.
pub fn search(query: &str, profile_dir: &Path) -> Result<Vec<Game>, Failed> {
    if !allowed(profile_dir) {
        return Err(Failed::Vpn);
    }
    let url = format!(
        "https://apis.roblox.com/search-api/omni-search?searchQuery={}&sessionId={}&pageType=all",
        percent_encoding::utf8_percent_encode(query, percent_encoding::NON_ALPHANUMERIC),
        // A new one each time, so searches are not tied together by it.
        glib::uuid_string_random(),
    );
    match http::get_json(&url) {
        Ok(answer) => Ok(parse(&answer)),
        Err(e) => {
            let why = match e {
                Unreachable::Status { status, .. } => format!("HTTP {status}"),
                Unreachable::Malformed { .. } => "an answer that is not JSON".into(),
                _ => "nothing answered".into(),
            };
            tracing::warn!(target: "launch", "the game search failed: {why}");
            Err(Failed::NoAnswer)
        }
    }
}

fn parse(answer: &Value) -> Vec<Game> {
    let groups = answer["searchResults"].as_array().map(Vec::as_slice).unwrap_or_default();
    groups
        .iter()
        .filter(|group| group["contentGroupType"] == "Game")
        .map(|group| &group["contents"][0])
        .filter(|game| game["isSponsored"] != true)
        .filter_map(|game| {
            let votes = |key: &str| game[key].as_u64().unwrap_or(0);
            let (up, down) = (votes("totalUpVotes"), votes("totalDownVotes"));
            Some(Game {
                universe: game["universeId"].as_u64()?,
                place: game["rootPlaceId"].as_u64().filter(|&place| place > 0)?,
                name: one_line(game["name"].as_str()?),
                players: votes("playerCount"),
                liked: (up + down > 0).then(|| (up * 100 + (up + down) / 2) / (up + down)),
                creator: one_line(game["creatorName"].as_str().unwrap_or_default()),
                verified: game["creatorHasVerifiedBadge"] == true,
                icon: None,
            })
        })
        .take(MOST)
        .collect()
}

fn one_line(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fill in who made each game and its icon. What does not arrive stays empty.
pub fn decorate(mut games: Vec<Game>) -> Vec<Game> {
    if games.is_empty() {
        return games;
    }
    let ids = games.iter().map(|game| game.universe.to_string()).collect::<Vec<_>>().join(",");
    let details = format!("https://games.roblox.com/v1/games?universeIds={ids}");
    let icons = format!(
        "https://thumbnails.roblox.com/v1/games/icons?universeIds={ids}\
         &returnPolicy=PlaceHolder&size=150x150&format=Jpeg&isCircular=false"
    );
    std::thread::scope(|scope| {
        let details = scope.spawn(|| http::get_json(&details).unwrap_or_default());
        let icons = http::get_json(&icons).unwrap_or_default();
        let fetches: Vec<_> = games
            .iter()
            .map(|game| {
                let url = icon_url(&icons, game.universe);
                scope.spawn(move || {
                    let url = url?;
                    // The image servers sometimes answer 503 and then do not.
                    let png = http::get_bytes(&url).or_else(|_| http::get_bytes(&url)).ok()?;
                    gdk::Texture::from_bytes(&glib::Bytes::from_owned(png)).ok()
                })
            })
            .collect();
        let icons: Vec<_> = fetches.into_iter().map(|fetch| fetch.join().ok().flatten()).collect();
        let details = details.join().unwrap_or_default();
        for (game, icon) in games.iter_mut().zip(icons) {
            game.icon = icon;
            add_creator(game, &details);
        }
    });
    games
}

fn add_creator(game: &mut Game, details: &Value) {
    let entries = details["data"].as_array().map(Vec::as_slice).unwrap_or_default();
    if let Some(entry) = entries.iter().find(|entry| entry["id"] == game.universe) {
        game.creator = entry["creator"]["name"].as_str().unwrap_or_default().trim().to_owned();
        game.verified = entry["creator"]["hasVerifiedBadge"] == true;
    }
}

/// Only Roblox's own image servers, because the address comes out of an answer.
fn icon_url(icons: &Value, universe: u64) -> Option<String> {
    let entry = icons["data"].as_array()?.iter().find(|entry| entry["targetId"] == universe)?;
    let url = entry["imageUrl"].as_str().filter(|_| entry["state"] == "Completed")?;
    let host = url_policy::host_of(url).ok().filter(|_| url.starts_with("https://"))?;
    host.ends_with(".rbxcdn.com").then(|| url.to_owned())
}

/// `38699` as `38,699`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let groups: Vec<_> = digits.as_bytes().rchunks(3).rev().map(String::from_utf8_lossy).collect();
    groups.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn found(universe: u64, place: u64, up: u64, down: u64) -> Value {
        json!({ "contentGroupType": "Game", "contents": [{
            "universeId": universe, "rootPlaceId": place, "name": " A\ngame ", "playerCount": 12,
            "totalUpVotes": up, "totalDownVotes": down, "isSponsored": false, "creatorName": "",
        }] })
    }

    #[test]
    fn games_are_read_and_everything_else_is_left_out() {
        let mut advert = found(3, 30, 1, 1);
        advert["contents"][0]["isSponsored"] = json!(true);
        let user = json!({ "contentGroupType": "User", "contents": [{ "universeId": 4, "rootPlaceId": 40 }] });
        let answer = json!({ "searchResults": [user, advert, found(1, 10, 905, 95), found(2, 20, 0, 0)] });
        let games = parse(&answer);
        assert_eq!(games.iter().map(|g| g.place).collect::<Vec<_>>(), [10, 20]);
        assert_eq!((games[0].name.as_str(), games[0].liked, games[1].liked), ("A game", Some(91), None));
        assert_eq!((games[0].creator.as_str(), games[0].verified), ("", false));
    }

    #[test]
    fn a_creator_the_search_names_is_read() {
        let mut first = found(1, 10, 1, 0);
        first["contents"][0]["creatorName"] = json!(" Some\nbody ");
        first["contents"][0]["creatorHasVerifiedBadge"] = json!(true);
        let games = parse(&json!({ "searchResults": [first] }));
        assert_eq!((games[0].creator.as_str(), games[0].verified), ("Some body", true));
    }

    #[test]
    fn an_answer_in_another_shape_is_no_games() {
        for answer in [json!(null), json!({}), json!({ "searchResults": [{ "contentGroupType": "Game" }] })] {
            assert_eq!(parse(&answer), []);
        }
    }

    #[test]
    fn there_are_never_more_than_fit() {
        let answer = json!({ "searchResults": (1..20).map(|i| found(i, i, 1, 0)).collect::<Vec<_>>() });
        assert_eq!(parse(&answer).len(), MOST);
    }

    #[test]
    fn the_creator_is_matched_by_id() {
        let mut game = parse(&json!({ "searchResults": [found(7, 70, 1, 0)] })).remove(0);
        let entry = |id: u64, name: &str| json!({ "id": id, "creator": { "name": name, "hasVerifiedBadge": true } });
        add_creator(&mut game, &json!({ "data": [entry(8, "Wrong"), entry(7, "Right")] }));
        assert_eq!((game.creator.as_str(), game.verified), ("Right", true));
    }

    #[test]
    fn an_icon_comes_only_from_robloxs_image_servers() {
        let icons = |url: &str| json!({ "data": [{ "targetId": 1, "state": "Completed", "imageUrl": url }] });
        assert!(icon_url(&icons("https://tr.rbxcdn.com/x/150/150/Image/Png/noFilter"), 1).is_some());
        for bad in [
            "http://tr.rbxcdn.com/x",
            "https://example.com/x",
            "https://rbxcdn.com.example.com/x",
            "https://example.com?.rbxcdn.com/x",
            "",
        ] {
            assert_eq!(icon_url(&icons(bad), 1), None, "{bad}");
        }
        assert_eq!(icon_url(&icons("https://tr.rbxcdn.com/x"), 2), None);
    }

    #[test]
    fn nothing_is_sent_when_the_profiles_vpn_check_fails() {
        let dir = tempfile::tempdir().unwrap();
        let refuses = cordial_shell::network::NetworkConfig {
            mode: cordial_shell::network::Mode::VpnRequired,
            check: vec!["false".into()],
        };
        cordial_shell::network::save(dir.path(), &refuses).unwrap();
        assert_eq!(search("anything", dir.path()), Err(Failed::Vpn));
    }

    #[test]
    fn player_counts_are_grouped() {
        assert_eq!([0, 999, 1000, 38699, 1234567].map(grouped), ["0", "999", "1,000", "38,699", "1,234,567"]);
    }
}
