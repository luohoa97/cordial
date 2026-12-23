//! Looking games up by name for the launcher's bar.
//!
//! **Roblox's search endpoint is undocumented**, so everything here may stop
//! answering one day. A link and a place ID are read by `deep_link` without any
//! of it and must keep working when it does (ADR-082).
//!
//! Blocking throughout: call it from a worker.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use cordial_shell::network;
use cordial_update::{http, url_policy, Unreachable};
use libadwaita::gtk::{gdk, glib};
use serde_json::Value;

use crate::browser_account::{self, Playability};

/// As many as the page has room for at its designed size.
pub const MOST: usize = 6;

/// How old a kept icon gets before it is asked for again. It is shown until then.
const ICON_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// A row under the bar.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Game {
    pub universe: u64,
    pub place: u64,
    pub name: String,
    pub players: Option<u64>,
    /// Percent, once anybody has voted.
    pub liked: Option<u64>,
    /// Empty until [`decorate`], which is a second request, unless it was played.
    pub creator: String,
    pub verified: bool,
    pub icon: Option<gdk::Texture>,
    /// Why it cannot be played, where Roblox said so. These are the last ones.
    pub unavailable: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    /// The profile requires a VPN and its check did not pass (ADR-016).
    Vpn,
    NoAnswer,
}

/// What Roblox says about a game now, to anybody who asks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    pub name: String,
    pub creator: String,
    pub verified: bool,
    pub playing: Option<u64>,
    /// Unix seconds. Roblox does not say what counts as an update.
    pub updated: Option<i64>,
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

/// Whether every word of `query` begins a word of `name`. The last one is often
/// not finished yet.
pub fn matches(query: &str, name: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        let text = text.to_lowercase().replace(['\'', '\u{2019}'], "");
        text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_owned).collect()
    };
    let (query, name) = (words(query), words(name));
    // Japanese, for one, puts no spaces between its words.
    let begins = |word: &String, typed: &String| word.starts_with(typed) || !typed.is_ascii() && word.contains(typed);
    !query.is_empty() && query.iter().all(|typed| name.iter().any(|word| begins(word, typed)))
}

/// `played` with what the search says about them, then the rest of `found`. The
/// first ones are on the page before the answer and must not move when it comes,
/// or Return would join another game. For the same reason they stay among the
/// games that can be played.
pub fn merge(mut played: Vec<Game>, mut found: Vec<Game>) -> Vec<Game> {
    for game in &mut played {
        if let Some(at) = found.iter().position(|other| other.universe == game.universe) {
            let Game { name, players, liked, .. } = found.remove(at);
            *game = Game { name, players, liked, ..std::mem::take(game) };
        }
    }
    let (unavailable, found): (Vec<_>, Vec<_>) = found.into_iter().partition(|game| game.unavailable.is_some());
    played.extend(found);
    played.truncate(MOST);
    played.extend(unavailable);
    played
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
        Ok(answer) => {
            let mut games = parse(&answer);
            mark(&mut games, profile_dir, &ASKED, |new| browser_account::playability(profile_dir, new));
            Ok(fitting(games))
        }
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

/// Why games cannot be played, by universe, `None` for one that can. Every letter
/// typed is a search for mostly the same games.
struct Asked {
    profile: PathBuf,
    since: Instant,
    why: HashMap<u64, Option<&'static str>>,
}

static ASKED: Mutex<Option<Asked>> = Mutex::new(None);

/// How long the above holds. Somebody may sign in to another account, or a game
/// may open.
const ASKED_AGE: Duration = Duration::from_secs(10 * 60);

/// The reason to show for a game that cannot be played. One for sale can be:
/// Roblox sells it on the way in.
fn why_not(game: &Playability) -> Option<&'static str> {
    match game.status.as_str() {
        _ if game.is_playable => None,
        "PurchaseRequired" => None,
        "DeviceRestricted" => Some("Not on this device"),
        status if status.starts_with("InsufficientPermission") || status.ends_with("Private") => Some("Private"),
        status if status.starts_with("ContextualPlayability") => Some("Restricted by Roblox"),
        _ => Some("Not available"),
    }
}

/// Fill in why games cannot be played, as far as `ask` finds out. It is asked
/// only for games it has not answered for on this profile.
fn mark(
    games: &mut [Game],
    profile: &Path,
    asked: &Mutex<Option<Asked>>,
    ask: impl FnOnce(&[u64]) -> Option<Vec<Playability>>,
) {
    let lock = || asked.lock().unwrap_or_else(PoisonError::into_inner);
    let mut why = lock()
        .as_ref()
        .filter(|asked| asked.profile == profile && asked.since.elapsed() < ASKED_AGE)
        .map(|asked| asked.why.clone());
    let new: Vec<u64> = games.iter().map(|game| game.universe).collect();
    let new: Vec<u64> =
        new.into_iter().filter(|universe| why.as_ref().is_none_or(|why| !why.contains_key(universe))).collect();
    // Not under the lock: it takes a request.
    if let Some(answer) = (!new.is_empty()).then(|| ask(&new)).flatten() {
        let mut asked = lock();
        // Another profile may have asked in the meantime.
        let kept = asked.take().filter(|kept| why.is_some() && kept.profile == profile);
        let mut kept =
            kept.unwrap_or_else(|| Asked { profile: profile.into(), since: Instant::now(), why: HashMap::new() });
        kept.why.extend(answer.iter().map(|game| (game.universe_id, why_not(game))));
        why = Some(kept.why.clone());
        *asked = Some(kept);
    }
    for game in games {
        game.unavailable = why.as_ref().and_then(|why| why.get(&game.universe).copied().flatten());
    }
}

/// The first [`MOST`] games that can be played, then the others that would have
/// been among them.
fn fitting(mut games: Vec<Game>) -> Vec<Game> {
    let mut room = MOST;
    games.retain(|game| {
        let fits = room > 0;
        room -= usize::from(fits && game.unavailable.is_none());
        fits
    });
    games.sort_by_key(|game| game.unavailable.is_some());
    games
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
                players: Some(votes("playerCount")),
                liked: (up + down > 0).then(|| (up * 100 + (up + down) / 2) / (up + down)),
                ..Default::default()
            })
        })
        // Some to spare for `fitting`.
        .take(2 * MOST)
        .collect()
}

fn one_line(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fill in who made each game and its icon. What does not arrive stays empty.
pub fn decorate(mut games: Vec<Game>) -> Vec<Game> {
    let all: Vec<u64> = games.iter().map(|game| game.universe).collect();
    let plain: Vec<u64> = games.iter().filter(|game| game.icon.is_none()).map(|game| game.universe).collect();
    std::thread::scope(|scope| {
        let details = scope.spawn(|| details(&all).unwrap_or_default());
        let mut icons = icons(&plain, 150);
        let details = details.join().unwrap_or_default();
        for game in &mut games {
            if let Some((icon, _)) = icons.remove(&game.universe) {
                game.icon = Some(icon);
            }
            if let Some(details) = details.get(&game.universe) {
                (game.creator, game.verified) = (details.creator.clone(), details.verified);
                game.players = game.players.or(details.playing);
            }
        }
    });
    games
}

/// What Roblox says now about games played before. `None` without an answer, or
/// without the profile's VPN: which games it played is as much its business as
/// what it searches for.
pub fn details_for(universes: &[u64], profile_dir: &Path) -> Option<HashMap<u64, Details>> {
    if !allowed(profile_dir) {
        return None;
    }
    details(universes)
}

fn details(universes: &[u64]) -> Option<HashMap<u64, Details>> {
    if universes.is_empty() {
        return None;
    }
    let url = format!("https://games.roblox.com/v1/games?universeIds={}", listed(universes));
    http::get_json(&url).ok().map(|answer| parse_details(&answer))
}

fn parse_details(answer: &Value) -> HashMap<u64, Details> {
    let entries = answer["data"].as_array().map(Vec::as_slice).unwrap_or_default();
    entries
        .iter()
        .filter_map(|entry| {
            let updated = entry["updated"].as_str().and_then(|at| glib::DateTime::from_iso8601(at, None).ok());
            let details = Details {
                name: one_line(entry["name"].as_str().unwrap_or_default()),
                creator: one_line(entry["creator"]["name"].as_str().unwrap_or_default()),
                verified: entry["creator"]["hasVerifiedBadge"] == true,
                playing: entry["playing"].as_u64(),
                updated: updated.map(|at| at.to_unix()),
            };
            Some((entry["id"].as_u64()?, details))
        })
        .collect()
}

/// An icon, and the file it came in.
pub type Icon = (gdk::Texture, glib::Bytes);

/// The icons of games played before, by universe, with [`details_for`]'s rule.
pub fn icons_for(universes: &[u64], size: u32, profile_dir: &Path) -> HashMap<u64, Icon> {
    if universes.is_empty() || !allowed(profile_dir) {
        return HashMap::new();
    }
    icons(universes, size)
}

/// `size` is one Roblox has: 150, 256 or 512.
fn icons(universes: &[u64], size: u32) -> HashMap<u64, Icon> {
    if universes.is_empty() {
        return HashMap::new();
    }
    let answer = http::get_json(&format!(
        "https://thumbnails.roblox.com/v1/games/icons?universeIds={}\
         &returnPolicy=PlaceHolder&size={size}x{size}&format=Png&isCircular=false",
        listed(universes)
    ))
    .unwrap_or_default();
    std::thread::scope(|scope| {
        let fetches: Vec<_> = universes
            .iter()
            .map(|&universe| {
                let url = icon_url(&answer, universe);
                scope.spawn(move || {
                    let url = url?;
                    // The image servers sometimes answer 503 and then do not.
                    let png = http::get_bytes(&url).or_else(|_| http::get_bytes(&url)).ok()?;
                    Some((universe, read_icon(png)?))
                })
            })
            .collect();
        fetches.into_iter().filter_map(|fetch| fetch.join().ok().flatten()).collect()
    })
}

fn read_icon(png: Vec<u8>) -> Option<Icon> {
    let png = glib::Bytes::from_owned(png);
    Some((gdk::Texture::from_bytes(&png).ok()?, png))
}

/// The icons kept in `dir`, and which of `universes` to ask Roblox for: those
/// without one and those whose icon is old.
///
/// Whatever is there for any other game is deleted, so `dir` never holds more
/// than the cards show.
pub fn kept_icons(universes: &[u64], size: u32, dir: &Path) -> (HashMap<u64, gdk::Texture>, Vec<u64>) {
    let (mut kept, mut ask) = (HashMap::new(), universes.to_vec());
    for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (file.path(), file.file_name());
        let Some(&universe) = universes.iter().find(|&&universe| name == *icon_name(universe, size)) else {
            let _ = std::fs::remove_file(path);
            continue;
        };
        let Some((icon, _)) = std::fs::read(path).ok().and_then(read_icon) else { continue };
        kept.insert(universe, icon);
        // A date in the future counts as old.
        let age = file.metadata().and_then(|about| about.modified()).ok().and_then(|at| at.elapsed().ok());
        if age.is_some_and(|age| age < ICON_AGE) {
            ask.retain(|&other| other != universe);
        }
    }
    (kept, ask)
}

fn icon_name(universe: u64, size: u32) -> String {
    format!("{universe}-{size}.png")
}

/// Keep `png` in `dir` for the next start. Not being able to only costs that.
pub fn keep_icon(universe: u64, size: u32, png: &[u8], dir: &Path) {
    let name = icon_name(universe, size);
    let tmp = dir.join(format!("{name}.tmp"));
    let kept = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&tmp, png))
        .and_then(|()| std::fs::rename(&tmp, dir.join(&name)));
    if let Err(e) = kept {
        tracing::debug!(target: "window", "could not keep a game's icon: {e}");
    }
}

fn listed(universes: &[u64]) -> String {
    universes.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
}

/// The picture of a game, or of a user: both answers have this shape. Only
/// Roblox's own image servers, because the address comes out of an answer.
pub fn icon_url(icons: &Value, universe: u64) -> Option<String> {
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
    }

    #[test]
    fn an_answer_in_another_shape_is_no_games() {
        for answer in [json!(null), json!({}), json!({ "searchResults": [{ "contentGroupType": "Game" }] })] {
            assert_eq!(parse(&answer), []);
        }
    }

    #[test]
    fn a_game_that_cannot_be_played_makes_room_and_goes_last() {
        let all = json!({ "searchResults": (1..20).map(|i| found(i, i, 1, 0)).collect::<Vec<_>>() });
        let asked = Mutex::new(None);
        let said = |universe_id, status: &str| Playability { universe_id, status: status.into(), is_playable: false };
        let shown = |profile: &str, ask: &dyn Fn(&[u64]) -> Option<Vec<Playability>>| -> Vec<u64> {
            let mut games = parse(&all);
            mark(&mut games, Path::new(profile), &asked, ask);
            fitting(games).iter().map(|game| game.universe).collect()
        };
        // Signed out, or no answer: everything stays, and it is asked again.
        assert_eq!(shown("a", &|_| None), [1, 2, 3, 4, 5, 6]);
        // 12 would not have been among the first ones anyway, and 3 is for sale.
        let answer = |new: &[u64]| {
            assert_eq!(new.len(), 2 * MOST);
            let paid = said(3, "PurchaseRequired");
            let mut answer = vec![said(2, "DeviceRestricted"), paid, said(5, "UnderReview"), said(12, "UnderReview")];
            answer
                .extend([1, 4, 6, 7, 8, 9, 10, 11].map(|id| Playability { is_playable: true, ..said(id, "Playable") }));
            Some(answer)
        };
        assert_eq!(shown("a", &answer), [1, 3, 4, 6, 7, 8, 2, 5]);
        assert_eq!(shown("a", &|_| panic!("asked twice")), [1, 3, 4, 6, 7, 8, 2, 5]);
        // Another profile is another account.
        assert_eq!(shown("b", &|_| None), [1, 2, 3, 4, 5, 6]);
        // Also when it is chosen while the first one's answer is on its way.
        let row = |universe| Game { universe, ..Default::default() };
        let late = |_: &[u64]| {
            mark(&mut [row(1)], Path::new("b"), &asked, |_| Some(vec![said(1, "UnderReview")]));
            Some(vec![said(30, "UnderReview")])
        };
        mark(&mut [row(30)], Path::new("a"), &asked, late);
        let mut games = [row(30)];
        mark(&mut games, Path::new("b"), &asked, |_| None);
        assert_eq!(games[0].unavailable, None);
    }

    #[test]
    fn a_reason_is_short_and_there_for_every_status() {
        let why = |status: &str| why_not(&Playability { universe_id: 1, status: status.into(), is_playable: false });
        assert_eq!(why("PurchaseRequired"), None);
        assert_eq!(why("InsufficientPermissionEditorsOnly"), Some("Private"));
        assert_eq!(why("ContextualPlayabilityUnrated"), Some("Restricted by Roblox"));
        assert_eq!(why("SomethingNew"), Some("Not available"));
    }

    #[test]
    fn details_are_read_by_id_and_a_date_is_a_time() {
        let answer = json!({ "data": [
            { "id": 7, "name": " A\ngame ", "playing": 12, "updated": "1970-01-02T00:00:00.007Z",
              "creator": { "name": "Right", "hasVerifiedBadge": true } },
            { "id": 8, "updated": "soon" }, { "name": "no id" },
        ] });
        let details = parse_details(&answer);
        let expected = Details {
            name: "A game".into(),
            creator: "Right".into(),
            verified: true,
            playing: Some(12),
            updated: Some(86_400),
        };
        assert_eq!((details.len(), &details[&7], &details[&8]), (2, &expected, &Details::default()));
        assert!(parse_details(&json!(null)).is_empty());
    }

    #[test]
    fn a_played_game_is_found_by_the_beginnings_of_its_words() {
        let name = "\u{1f6a8}BARRY'S PRISON RUN! \u{1f525} [MEGA UPDATE]";
        for query in ["b", "barrys", "Barry\u{2019}s p", "run mega", "PRISON"] {
            assert!(matches(query, name), "{query}");
        }
        for query in ["", "!", "arry", "prison life"] {
            assert!(!matches(query, name), "{query}");
        }
        assert!(matches("\u{30a2}", "\u{30c9}\u{30a2}"));
    }

    #[test]
    fn played_games_keep_their_place_when_the_answer_comes() {
        let row = |universe, name: &str| Game { universe, name: name.into(), ..Default::default() };
        let mine = |universe| Game { place: 99, creator: "Me".into(), ..row(universe, "Old") };
        let found = (1..=6).map(|i| Game { players: Some(i), ..row(i, "New") }).collect();
        let rows = merge(vec![mine(9), mine(3)], found);
        assert_eq!(rows.iter().map(|game| game.universe).collect::<Vec<_>>(), [9, 3, 1, 2, 4, 5]);
        assert_eq!(rows[0], mine(9));
        assert_eq!(rows[1], Game { name: "New".into(), players: Some(3), ..mine(3) });
        // One that cannot be played is under all of them and takes no room.
        let mut found: Vec<Game> = (1..=6).map(|i| row(i, "New")).collect();
        found.push(Game { unavailable: Some("Private"), ..row(7, "New") });
        let rows = merge(vec![mine(9)], found);
        assert_eq!(rows.iter().map(|game| game.universe).collect::<Vec<_>>(), [9, 1, 2, 3, 4, 5, 7]);
    }

    #[test]
    fn icons_are_kept_until_they_are_old_or_their_game_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let icons = dir.path().join("icons");
        assert_eq!(kept_icons(&[1], 256, &icons), (HashMap::new(), vec![1]));
        use libadwaita::gtk::prelude::TextureExt;
        let pixel = glib::Bytes::from_static(&[255; 4]);
        let png = gdk::MemoryTexture::new(1, 1, gdk::MemoryFormat::R8g8b8a8, &pixel, 4).save_to_png_bytes();
        for universe in [1, 2, 3] {
            keep_icon(universe, 256, &png, &icons);
        }
        keep_icon(4, 256, b"not a picture", &icons);
        let old = std::time::SystemTime::now() - ICON_AGE * 2;
        std::fs::File::options().write(true).open(icons.join("2-256.png")).unwrap().set_modified(old).unwrap();
        // 3 is no longer on a card.
        let (kept, ask) = kept_icons(&[1, 2, 4], 256, &icons);
        let mut shown: Vec<u64> = kept.into_keys().collect();
        shown.sort_unstable();
        assert_eq!((shown, ask), (vec![1, 2], vec![2, 4]));
        assert!(!icons.join("3-256.png").exists());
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
        assert!(icons_for(&[13058], 256, dir.path()).is_empty());
        assert_eq!(details_for(&[13058], dir.path()), None);
    }

    #[test]
    fn player_counts_are_grouped() {
        assert_eq!([0, 999, 1000, 38699, 1234567].map(grouped), ["0", "999", "1,000", "38,699", "1,234,567"]);
    }
}
