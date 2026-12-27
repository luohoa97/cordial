//! Looking games up by name for the launcher's bar.
//!
//! Roblox's search endpoint is undocumented and may stop answering; a link or
//! place ID, read by `deep_link`, must keep working when it does (ADR-082).
//! Blocking: call it from a worker.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use cordial_shell::{character, network};
use cordial_update::http::{self, Answer};
use cordial_update::Unreachable;
use libadwaita::gtk::{gdk, glib};
use libadwaita::prelude::TextureExt;
use serde_json::Value;

use crate::browser_account::{self, Playability};

/// As many as the page has room for at its designed size.
pub const MOST: usize = 6;

/// How old a kept picture gets before it is asked for again. It is shown until then.
const PICTURE_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long one request may take. Somebody is looking at the rows, so not the 20
/// seconds `cordial_update` gives a download page.
const LIMIT: Duration = Duration::from_secs(5);

/// The longest Roblox may ask to be left alone for the search to be tried again.
/// It said five seconds on 2026-12-22. Trying sooner than it says is no use.
const LONGEST_PAUSE: Duration = Duration::from_secs(10);

/// How long a profile's VPN check may take before it counts as failed.
const CHECK_LIMIT: Duration = Duration::from_secs(10);

/// The most of a game's or a creator's name that is kept, in characters. A label
/// is laid out on the main thread, however long its text is.
const LONGEST_NAME: usize = 100;

/// The largest file taken for an icon, in bytes. GTK only says how many pixels one
/// has after decoding it, so this is what bounds the decoding. One of 150 by 150
/// is about 12 KB.
const LARGEST_ICON: usize = 256 * 1024;

/// The most pixels an icon may be across: the largest size Roblox has.
const WIDEST_ICON: i32 = 512;

/// The same for the pictures of the games played and for the avatar, which are
/// shown larger. This is an avatar without any compression.
const LARGEST_PICTURE: usize = 2 * 1024 * 1024;
const WIDEST_PICTURE: i32 = 768;

/// A row under the bar.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Game {
    pub universe: u64,
    pub place: u64,
    pub name: String,
    pub players: Option<u64>,
    /// Percent, once anybody has voted.
    pub liked: Option<u64>,
    /// The search says it for the first game or so. Empty for the others until
    /// [`decorate`], which is a second request, unless it was played.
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
    /// That check is still running for an earlier search.
    Checking,
    /// Roblox has had too many searches from here, and takes the next one after
    /// this long.
    Busy(Duration),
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
    /// The place the game starts in.
    pub root_place: Option<u64>,
}

/// How long the answer to a search is used again. It has the numbers of players
/// in it.
const ANSWER_AGE: Duration = Duration::from_secs(60);

/// How many games stay known. A decoded icon is 90 KB.
const MOST_KEPT: usize = 200;

/// What Roblox has answered, since every few letters typed is a search for mostly
/// the same games. In memory only: what somebody looked for is written nowhere.
struct Kept {
    answers: Vec<(String, SystemTime, Vec<Game>)>,
    creators: Vec<(u64, Details)>,
    icons: Vec<(u64, gdk::Texture)>,
}

static KEPT: Mutex<Kept> = Mutex::new(Kept::new());

fn lock(kept: &Mutex<Kept>) -> MutexGuard<'_, Kept> {
    kept.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Kept {
    const fn new() -> Kept {
        Kept { answers: Vec::new(), creators: Vec::new(), icons: Vec::new() }
    }

    /// The wall clock, as the monotonic one stands still while the machine sleeps.
    fn answer(&mut self, query: &str, now: SystemTime) -> Option<Vec<Game>> {
        self.answers.retain(|(_, at, _)| now.duration_since(*at).is_ok_and(|age| age < ANSWER_AGE));
        self.answers.iter().find(|(kept, ..)| kept == query).map(|(.., games)| games.clone())
    }

    fn keep_creator(&mut self, universe: u64, details: Details) {
        if !details.creator.is_empty() {
            keep(&mut self.creators, universe, details);
        }
    }

    fn fill(&self, games: &mut [Game]) {
        for game in games {
            if let Some((_, known)) = self.creators.iter().find(|(universe, _)| *universe == game.universe) {
                (game.creator, game.verified) = (known.creator.clone(), known.verified);
            }
            // A played game has its card's.
            if game.icon.is_none() {
                let kept = self.icons.iter().find(|(universe, _)| *universe == game.universe);
                game.icon = kept.map(|(_, icon)| icon.clone());
            }
        }
    }
}

fn keep<T>(list: &mut Vec<(u64, T)>, universe: u64, what: T) {
    list.retain(|(other, _)| *other != universe);
    list.push((universe, what));
    if list.len() > MOST_KEPT {
        list.remove(0);
    }
}

/// Two queries Roblox gives the same answer to.
fn normal(query: &str) -> String {
    one_line(query).to_lowercase()
}

/// What sends a request. The tests have their own.
type Fetch<'a> = &'a (dyn Fn(&str) -> Result<Answer, Unreachable> + Sync);

fn fetch(url: &str) -> Result<Answer, Unreachable> {
    http::get_within(url, LIMIT)
}

/// For the cards, which are there without it.
fn fetch_slowly(url: &str) -> Result<Answer, Unreachable> {
    http::get_within(url, Duration::from_secs(20))
}

/// Whether this profile may ask Roblox for anything now (ADR-016). One that
/// requires a VPN also gets new connections, since the ones there may have been
/// opened by another profile before the VPN was up.
fn allowed(profile_dir: &Path, limit: Duration) -> bool {
    let allowed = network::passes_within(profile_dir, limit);
    if allowed && network::load(profile_dir).is_ok_and(|config| config.mode == network::Mode::VpnRequired) {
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
/// played ones are on screen before the answer and must not move, nor drop out
/// of the playable games, or Return would join another game.
pub fn merge(mut played: Vec<Game>, mut found: Vec<Game>) -> Vec<Game> {
    for game in &mut played {
        if let Some(at) = found.iter().position(|other| other.universe == game.universe) {
            let Game { name, players, liked, icon, .. } = found.remove(at);
            let icon = game.icon.take().or(icon);
            *game = Game { name, players, liked, icon, ..std::mem::take(game) };
        }
    }
    let (unavailable, found): (Vec<_>, Vec<_>) = found.into_iter().partition(|game| game.unavailable.is_some());
    played.extend(found);
    played.truncate(MOST);
    played.extend(unavailable);
    played
}

/// Whether what is shown without a search may be asked for on this profile now.
pub fn may_ask(profile_dir: &Path) -> bool {
    allowed(profile_dir, CHECK_LIMIT)
}

/// The picture of a player at this address, for Frostbite's sleigh. Blocking, and the
/// caller checks the profile's VPN first (ADR-016).
pub fn avatar(url: &str) -> Option<gdk::Texture> {
    let png = http::get_bytes(Some(url).filter(|url| character::is_robloxs(url))?).ok()?;
    read_picture(png, LARGEST_PICTURE, 720).map(|(picture, _)| picture)
}

/// The profile that searches are made for. Choosing another one makes a new one of
/// these and cancels the old.
pub struct Asker {
    pub dir: PathBuf,
    cancelled: AtomicBool,
    checking: AtomicBool,
    /// [`CHECK_LIMIT`], but for the tests.
    limit: Duration,
}

impl Asker {
    pub fn new(dir: PathBuf) -> Asker {
        Asker { dir, cancelled: AtomicBool::new(false), checking: AtomicBool::new(false), limit: CHECK_LIMIT }
    }

    /// Send nothing more for this profile.
    pub fn cancel(&self) {
        self.cancelled.store(true, SeqCst);
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(SeqCst)
    }

    /// [`allowed`], but never twice at once: the check is the user's own command,
    /// and a slow one would gain a process with every pause in the typing.
    fn check(&self) -> Result<(), Failed> {
        if self.checking.swap(true, SeqCst) {
            return Err(Failed::Checking);
        }
        let allowed = allowed(&self.dir, self.limit);
        self.checking.store(false, SeqCst);
        allowed.then_some(()).ok_or(Failed::Vpn)
    }

    fn send(&self, url: &str, fetch: Fetch) -> Result<Answer, Unreachable> {
        if self.cancelled() {
            return Err(Unreachable::Transport { url: String::new(), why: "another profile was chosen".into() });
        }
        fetch(url)
    }
}

/// The games Roblox lists for `query`; creators and icons of unseen ones come
/// from [`decorate`]. The VPN check comes before the kept results, so a profile
/// that fails it never reaches [`decorate`].
pub fn search(query: &str, asker: &Asker) -> Result<Vec<Game>, Failed> {
    asker.check()?;
    // The check can take a while.
    if asker.cancelled() {
        return Err(Failed::NoAnswer);
    }
    let mut games = find(query, &KEPT, SystemTime::now(), &fetch)?;
    if asker.cancelled() {
        return Err(Failed::NoAnswer);
    }
    // Not kept with the answer: it depends on the profile.
    mark(&mut games, &asker.dir, &ASKED, |new| browser_account::playability(&asker.dir, new));
    Ok(fitting(games))
}

/// Whether a [`search`] for `query` now would send nothing.
pub fn is_kept(query: &str) -> bool {
    lock(&KEPT).answer(&normal(query), SystemTime::now()).is_some()
}

fn find(query: &str, kept: &Mutex<Kept>, now: SystemTime, fetch: Fetch) -> Result<Vec<Game>, Failed> {
    let same = normal(query);
    let known = lock(kept).answer(&same, now);
    let answer = match known {
        Some(games) => Ok(games),
        // Not under the lock: it takes a request.
        None => ask(query, fetch).inspect(|games| {
            let mut kept = lock(kept);
            for game in games {
                let Game { creator, verified, .. } = game.clone();
                kept.keep_creator(game.universe, Details { creator, verified, ..Default::default() });
            }
            kept.answers.push((same, now, games.clone()));
        }),
    };
    answer.map(|mut games| {
        lock(kept).fill(&mut games);
        games
    })
}

/// The query goes in the log no more than a pasted link does: an [`Unreachable`]
/// prints the address it failed on, which has the query in it.
fn ask(query: &str, fetch: Fetch) -> Result<Vec<Game>, Failed> {
    let url = format!(
        "https://apis.roblox.com/search-api/omni-search?searchQuery={}&sessionId={}&pageType=all",
        percent_encoding::utf8_percent_encode(query, percent_encoding::NON_ALPHANUMERIC),
        // A new one each time, so searches are not tied together by it.
        glib::uuid_string_random(),
    );
    let (failed, why) = match fetch(&url) {
        Ok(Answer { status: 200, body, .. }) => match serde_json::from_slice(&body) {
            Ok(answer) => return Ok(parse(&answer)),
            Err(_) => (Failed::NoAnswer, "an answer that is not JSON".into()),
        },
        Ok(Answer { status, retry_after, .. }) => {
            let pause = retry_after.filter(|&pause| status == 429 && pause <= LONGEST_PAUSE);
            (pause.map_or(Failed::NoAnswer, Failed::Busy), format!("HTTP {status}"))
        }
        Err(_) => (Failed::NoAnswer, "nothing answered".into()),
    };
    tracing::warn!(target: "launch", "the game search failed: {why}");
    Err(failed)
}

fn json(url: &str, fetch: Fetch) -> Option<Value> {
    let answer = fetch(url).ok().filter(|answer| answer.status == 200);
    answer.and_then(|answer| serde_json::from_slice(&answer.body).ok())
}

/// An icon's file. The image servers sometimes answer 503 and then do not. After
/// anything else a second request is one more for the same answer.
fn image(url: &str, fetch: Fetch) -> Option<Vec<u8>> {
    let mut answer = fetch(url).ok()?;
    if answer.status == 503 {
        answer = fetch(url).ok()?;
    }
    (answer.status == 200).then_some(answer.body)
}

/// Why games cannot be played, by universe, `None` for one that can. Every letter
/// typed is a search for mostly the same games.
struct Asked {
    profile: PathBuf,
    since: Instant,
    why: HashMap<u64, Option<&'static str>>,
    /// When there was no answer, if that was the last time.
    failed: Option<Instant>,
}

static ASKED: Mutex<Option<Asked>> = Mutex::new(None);

/// How long the above holds. Somebody may sign in to another account, or a game
/// may open.
const ASKED_AGE: Duration = Duration::from_secs(10 * 60);

/// How long nothing is asked after no answer. An expired session never gets one,
/// and each search would send it again and wait for it.
const FAILED_AGE: Duration = Duration::from_secs(60);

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
    let (mut why, failed) = lock()
        .as_ref()
        .filter(|asked| asked.profile == profile && asked.since.elapsed() < ASKED_AGE)
        .map(|asked| (asked.why.clone(), asked.failed.is_some_and(|at| at.elapsed() < FAILED_AGE)))
        .unzip();
    let new: Vec<u64> = games.iter().map(|game| game.universe).collect();
    let new: Vec<u64> =
        new.into_iter().filter(|universe| why.as_ref().is_none_or(|why| !why.contains_key(universe))).collect();
    // Not under the lock: it takes a request.
    if !new.is_empty() && failed != Some(true) {
        let answer = ask(&new);
        let mut asked = lock();
        // Another profile may have asked in the meantime.
        let kept = asked.take().filter(|kept| why.is_some() && kept.profile == profile);
        let mut kept = kept.unwrap_or_else(|| Asked {
            profile: profile.into(),
            since: Instant::now(),
            why: HashMap::new(),
            failed: None,
        });
        kept.failed = answer.is_none().then(Instant::now);
        kept.why.extend(answer.iter().flatten().map(|game| (game.universe_id, why_not(game))));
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
                name: shown(game["name"].as_str()?),
                players: Some(votes("playerCount")),
                liked: percent(up, down),
                creator: shown(game["creatorName"].as_str().unwrap_or_default()),
                verified: game["creatorHasVerifiedBadge"] == true,
                ..Default::default()
            })
        })
        // Some to spare for `fitting`.
        .take(2 * MOST)
        .collect()
}

/// How much of the votes is `up`, rounded, if there are any.
fn percent(up: u64, down: u64) -> Option<u64> {
    let (up, all) = (u128::from(up), u128::from(up) + u128::from(down));
    (all > 0).then(|| ((up * 100 + all / 2) / all) as u64)
}

fn one_line(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A name out of an answer, as a row shows it.
fn shown(name: &str) -> String {
    one_line(name).chars().take(LONGEST_NAME).collect()
}

/// Find each game's creator and icon, calling `show` with all of them as each
/// arrives so a slow picture holds nothing back. Only right after a [`search`],
/// whose VPN check covers this.
pub fn decorate(games: Vec<Game>, asker: &Asker, show: impl Fn(Vec<Game>) + Sync) {
    decorate_with(games, &KEPT, &|url| asker.send(url, &fetch), &show);
}

fn decorate_with(games: Vec<Game>, kept: &Mutex<Kept>, fetch: Fetch, show: &(dyn Fn(Vec<Game>) + Sync)) {
    let lacking = |lacks: fn(&Game) -> bool| -> Vec<u64> {
        games.iter().filter(|game| lacks(game)).map(|game| game.universe).collect()
    };
    let unknown = lacking(|game| game.creator.is_empty() || game.players.is_none());
    let plain = lacking(|game| game.icon.is_none());
    let games = Mutex::new(games);
    let arrived = |learn: &dyn Fn(&mut Kept, &mut [Game])| {
        // Held while they are shown, or an earlier state could come after a later one.
        let mut games = games.lock().unwrap_or_else(PoisonError::into_inner);
        let mut kept = lock(kept);
        learn(&mut kept, &mut games);
        kept.fill(&mut games);
        drop(kept);
        show(games.clone());
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let found = details(&unknown, fetch).unwrap_or_default();
            if found.is_empty() {
                return;
            }
            arrived(&|kept, games| {
                for game in games {
                    if let Some(about) = found.get(&game.universe) {
                        kept.keep_creator(game.universe, about.clone());
                        // Not out of what is kept, where the number may be hours old.
                        game.players = game.players.or(about.playing);
                    }
                }
            });
        });
        icons(&plain, fetch, &|universes, (icon, _)| {
            arrived(&|kept, _| universes.iter().for_each(|&universe| keep(&mut kept.icons, universe, icon.clone())));
        });
    });
}

/// What Roblox says now about games played before. `None` without an answer, or
/// without the profile's VPN: which games it played is as much its business as
/// what it searches for.
pub fn details_for(universes: &[u64], profile_dir: &Path) -> Option<HashMap<u64, Details>> {
    if !may_ask(profile_dir) {
        return None;
    }
    details(universes, &fetch_slowly)
}

fn details(universes: &[u64], fetch: Fetch) -> Option<HashMap<u64, Details>> {
    if universes.is_empty() {
        return None;
    }
    let url = format!("https://games.roblox.com/v1/games?universeIds={}", listed(universes));
    json(&url, fetch).map(|answer| parse_details(&answer))
}

fn parse_details(answer: &Value) -> HashMap<u64, Details> {
    let entries = answer["data"].as_array().map(Vec::as_slice).unwrap_or_default();
    entries
        .iter()
        .filter_map(|entry| {
            let updated = entry["updated"].as_str().and_then(|at| glib::DateTime::from_iso8601(at, None).ok());
            let details = Details {
                name: shown(entry["name"].as_str().unwrap_or_default()),
                creator: shown(entry["creator"]["name"].as_str().unwrap_or_default()),
                verified: entry["creator"]["hasVerifiedBadge"] == true,
                playing: entry["playing"].as_u64(),
                updated: updated.map(|at| at.to_unix()),
                root_place: entry["rootPlaceId"].as_u64().filter(|&place| place > 0),
            };
            Some((entry["id"].as_u64()?, details))
        })
        .collect()
}

/// A picture, and the file it came in.
pub type Icon = (gdk::Texture, glib::Bytes);

/// How large a picture of a game is, one of the sizes Roblox has.
type Size = (u32, u32);

/// The size of a game's icon, the one picture that is not wide.
pub const SQUARE: Size = (150, 150);

/// The pictures of games played before, by universe, with [`details_for`]'s
/// rule: icons in [`SQUARE`], else the game page's first wide picture or
/// Roblox's own. JPEG, as PNG was almost five times larger.
pub fn pictures_for(universes: &[u64], size: Size, profile_dir: &Path) -> HashMap<u64, Icon> {
    if universes.is_empty() || !may_ask(profile_dir) {
        return HashMap::new();
    }
    if size == SQUARE {
        gathered(|got| icons(universes, &fetch_slowly, got))
    } else {
        wide_pictures(universes, size, &fetch_slowly)
    }
}

/// Every picture that `ask` hands on, by universe.
fn gathered(ask: impl FnOnce(&(dyn Fn(&[u64], Icon) + Sync))) -> HashMap<u64, Icon> {
    let found = Mutex::new(HashMap::new());
    ask(&|universes, picture| {
        let mut found = found.lock().unwrap_or_else(PoisonError::into_inner);
        found.extend(universes.iter().map(|&universe| (universe, picture.clone())));
    });
    found.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// What `user` calls themselves. Asked for without the account, and only when the
/// profile's VPN allows it. Blocking.
pub fn player_name(profile_dir: &Path, user: u64) -> Option<String> {
    let url = format!("https://users.roblox.com/v1/users/{user}");
    named(&may_ask(profile_dir).then(|| json(&url, &fetch_slowly))??)
}

fn named(user: &Value) -> Option<String> {
    let names = ["displayName", "name"].map(|key| shown(user[key].as_str().unwrap_or_default()));
    names.into_iter().find(|name| !name.is_empty())
}

fn wide_pictures(universes: &[u64], (width, height): Size, fetch: Fetch) -> HashMap<u64, Icon> {
    let url = format!(
        "https://thumbnails.roblox.com/v1/games/multiget/thumbnails?universeIds={}\
         &countPerUniverse=1&defaults=true&size={width}x{height}&format=Jpeg&isCircular=false",
        listed(universes)
    );
    gathered(|got| images(universes, &url, wide_url, read_wide, fetch, got))
}

/// The pictures kept in `dir`, and which of `universes` to ask Roblox for (none
/// kept, or old). Files for any other game are deleted, so `dir` holds no more
/// than the cards show.
pub fn kept_pictures(universes: &[u64], size: Size, dir: &Path) -> (HashMap<u64, gdk::Texture>, Vec<u64>) {
    let (mut kept, mut ask) = (HashMap::new(), universes.to_vec());
    for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (file.path(), file.file_name());
        let Some(&universe) = universes.iter().find(|&&universe| name == *picture_name(universe, size)) else {
            let _ = std::fs::remove_file(path);
            continue;
        };
        let Some((picture, _)) = std::fs::read(path).ok().and_then(read_wide) else { continue };
        kept.insert(universe, picture);
        // A date in the future counts as old.
        let age = file.metadata().and_then(|about| about.modified()).ok().and_then(|at| at.elapsed().ok());
        if age.is_some_and(|age| age < PICTURE_AGE) {
            ask.retain(|&other| other != universe);
        }
    }
    (kept, ask)
}

fn picture_name(universe: u64, (width, _): Size) -> String {
    format!("{universe}-{width}.jpg")
}

/// Keep `file` in `dir` for the next start. Not being able to only costs that.
pub fn keep_picture(universe: u64, size: Size, file: &[u8], dir: &Path) {
    let name = picture_name(universe, size);
    // Another launcher may be keeping the same one.
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let kept = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&tmp, file))
        .and_then(|()| std::fs::rename(&tmp, dir.join(&name)));
    if let Err(e) = kept {
        tracing::debug!(target: "window", "could not keep a game's picture: {e}");
    }
}

/// Hand each icon to `got` with the games it is for.
fn icons(universes: &[u64], fetch: Fetch, got: &(dyn Fn(&[u64], Icon) + Sync)) {
    let url = format!(
        "https://thumbnails.roblox.com/v1/games/icons?universeIds={}\
         &returnPolicy=PlaceHolder&size={}x{}&format=Jpeg&isCircular=false",
        listed(universes),
        SQUARE.0,
        SQUARE.1
    );
    images(universes, &url, icon_url, read_icon, fetch, got);
}

/// Ask `url` where the pictures are, find each game's in the answer with `find`, and
/// hand them to `got` as they come.
fn images(
    universes: &[u64],
    url: &str,
    find: fn(&Value, u64) -> Option<String>,
    read: fn(Vec<u8>) -> Option<Icon>,
    fetch: Fetch,
    got: &(dyn Fn(&[u64], Icon) + Sync),
) {
    if universes.is_empty() {
        return;
    }
    let answer = json(url, fetch).unwrap_or_default();
    // Two games can have the same picture.
    let mut urls: HashMap<String, Vec<u64>> = HashMap::new();
    for &universe in universes {
        if let Some(url) = find(&answer, universe) {
            urls.entry(url).or_default().push(universe);
        }
    }
    std::thread::scope(|scope| {
        for (url, universes) in &urls {
            scope.spawn(move || {
                if let Some(picture) = image(url, fetch).and_then(read) {
                    got(universes, picture);
                }
            });
        }
    });
}

fn read_icon(file: Vec<u8>) -> Option<Icon> {
    read_picture(file, LARGEST_ICON, WIDEST_ICON)
}

fn read_wide(file: Vec<u8>) -> Option<Icon> {
    read_picture(file, LARGEST_PICTURE, WIDEST_PICTURE)
}

/// A picture out of an answer, unless it is larger than `bytes` or more than `widest`
/// pixels across. What it says of itself is looked at first, because GTK would set
/// aside the memory for whatever a few bytes claim.
fn read_picture(file: Vec<u8>, bytes: usize, widest: i32) -> Option<Icon> {
    if file.len() > bytes || picture_size(&file).is_none_or(|(width, height)| width.max(height) > widest as u32) {
        return None;
    }
    let file = glib::Bytes::from_owned(file);
    let picture = gdk::Texture::from_bytes(&file).ok()?;
    (picture.width().max(picture.height()) <= widest).then_some((picture, file))
}

/// The size a PNG or JPEG file says it has. Roblox is asked for no other kind.
fn picture_size(file: &[u8]) -> Option<(u32, u32)> {
    let Some(mut rest) = file.strip_prefix(b"\xff\xd8") else { return character::png_size(file) };
    // Segments of a marker and a length, until the one that starts the frame.
    loop {
        let (&[0xff, marker, high, low], _) = rest.split_first_chunk()? else { return None };
        if marker == 0xff {
            rest = &rest[1..]; // padding
            continue;
        }
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            let side = |at: usize| Some(u32::from(u16::from_be_bytes(*rest.get(at..)?.first_chunk()?)));
            return Some((side(7)?, side(5)?));
        }
        rest = rest.get(2 + usize::from(u16::from_be_bytes([high, low]))..)?;
    }
}

fn listed(universes: &[u64]) -> String {
    universes.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
}

fn icon_url(icons: &Value, universe: u64) -> Option<String> {
    image_url(icons["data"].as_array()?.iter().find(|entry| entry["targetId"] == universe)?)
}

fn wide_url(pictures: &Value, universe: u64) -> Option<String> {
    let game = pictures["data"].as_array()?.iter().find(|entry| entry["universeId"] == universe)?;
    image_url(&game["thumbnails"][0])
}

/// Where a picture is, if it is there and on one of Roblox's image servers.
fn image_url(entry: &Value) -> Option<String> {
    let url = entry["imageUrl"].as_str().filter(|_| entry["state"] == "Completed")?;
    character::is_robloxs(url).then(|| url.to_owned())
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

    #[test]
    fn a_player_goes_by_the_name_they_show() {
        let name = |answer: &str| named(&serde_json::from_str(answer).unwrap());
        assert_eq!(name(r#"{"name": "somebody_1", "displayName": "Some\nbody"}"#).as_deref(), Some("Some body"));
        assert_eq!(name(r#"{"name": "somebody_1", "displayName": ""}"#).as_deref(), Some("somebody_1"));
        assert_eq!(name(r#"{"errors": []}"#), None);
    }
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::sync::mpsc;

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
    fn a_name_is_cut_off_at_a_length_a_label_can_take() {
        let mut long = found(1, 10, 1, 0);
        long["contents"][0]["name"] = json!("ドア ".repeat(100_000));
        long["contents"][0]["creatorName"] = json!("x".repeat(100_000));
        let games = parse(&json!({ "searchResults": [long] }));
        assert_eq!((games[0].name.chars().count(), games[0].creator.len()), (LONGEST_NAME, LONGEST_NAME));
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
        // Signed out, or no answer: everything stays, and it is asked again a
        // minute later.
        assert_eq!(shown("a", &|_| None), [1, 2, 3, 4, 5, 6]);
        assert_eq!(shown("a", &|_| panic!("asked again at once")), [1, 2, 3, 4, 5, 6]);
        asked.lock().unwrap().as_mut().unwrap().failed = Instant::now().checked_sub(FAILED_AGE);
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
            mark(&mut [row(1)], Path::new("c"), &asked, |_| Some(vec![said(1, "UnderReview")]));
            Some(vec![said(30, "UnderReview")])
        };
        mark(&mut [row(30)], Path::new("a"), &asked, late);
        let mut games = [row(30)];
        mark(&mut games, Path::new("c"), &asked, |_| None);
        assert_eq!(games[0].unavailable, None);
    }

    /// A Roblox that knows every game, and what it was asked.
    #[derive(Default)]
    struct Roblox {
        asked: Mutex<Vec<String>>,
        /// The ones the search finds.
        finds: Vec<u64>,
        /// What to answer 500 to.
        broken: &'static str,
        /// The games that share a picture.
        alike: Vec<u64>,
    }

    impl Roblox {
        fn answer(&self, url: &str) -> Said {
            let about = url.split("universeIds=").nth(1).map(|rest| rest.split('&').next().unwrap());
            let ids = || about.into_iter().flat_map(|ids| ids.split(',')).map(|id| id.parse::<u64>().unwrap());
            let (what, answer) = if url.contains("/omni-search?") {
                let found = self.finds.iter().map(|&id| found(id, id * 10, 1, 0));
                ("search".into(), json!({ "searchResults": found.collect::<Vec<_>>() }))
            } else if url.contains("/v1/games?") {
                let entry = |id| {
                    json!({ "id": id, "playing": 7,
                    "creator": { "name": format!("Maker {id}"), "hasVerifiedBadge": true } })
                };
                (format!("creators {}", about.unwrap()), json!({ "data": ids().map(entry).collect::<Vec<_>>() }))
            } else if url.contains("/v1/games/icons?") {
                let picture = |id| if self.alike.contains(&id) { 0 } else { id };
                let entry = |id| {
                    json!({ "targetId": id, "state": "Completed",
                    "imageUrl": format!("https://tr.rbxcdn.com/{}", picture(id)) })
                };
                (format!("icons {}", about.unwrap()), json!({ "data": ids().map(entry).collect::<Vec<_>>() }))
            } else {
                (format!("picture {}", url.rsplit('/').next().unwrap()), json!(null))
            };
            let status = if !self.broken.is_empty() && what.starts_with(self.broken) { 500 } else { 200 };
            let picture = what.starts_with("picture");
            self.asked.lock().unwrap().push(what);
            says(status, &if picture { a_picture(1) } else { answer.to_string().into_bytes() })
        }

        /// Search and decorate as the page does, and what that asked, sorted.
        fn after(&mut self, query: &str, finds: &[u64], seconds: u64, kept: &Mutex<Kept>) -> (Vec<Game>, Vec<String>) {
            self.finds = finds.to_vec();
            let now = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
            let games = find(query, kept, now, &|url| self.answer(url)).unwrap_or_default();
            let last = Mutex::new(games.clone());
            decorate_with(games, kept, &|url| self.answer(url), &|games| *last.lock().unwrap() = games);
            let games = last.into_inner().unwrap();
            let mut asked = std::mem::take(self.asked.get_mut().unwrap());
            asked.sort();
            (games, asked)
        }
    }

    fn a_picture(width: i32) -> Vec<u8> {
        let row = vec![7; width as usize * 3];
        let pixels = glib::Bytes::from(&row);
        gdk::MemoryTexture::new(width, 1, gdk::MemoryFormat::R8g8b8, &pixels, row.len()).save_to_png_bytes().to_vec()
    }

    #[test]
    fn a_picture_says_how_large_it_is_before_it_is_decoded() {
        assert_eq!(picture_size(&a_picture(3)), Some((3, 1)));
        // The start of one of Roblox's: a JFIF segment, a table and the frame.
        let jpeg = b"\xff\xd8\xff\xe0\0\x04JF\xff\xdb\0\x03\0\xff\xc0\0\x11\x08\x01\x0e\x01\xe0\x03";
        assert_eq!(picture_size(jpeg), Some((480, 270)));
        for end in 0..jpeg.len() - 1 {
            assert_eq!(picture_size(&jpeg[..end]), None, "{end}");
        }
        assert_eq!(picture_size(b"GIF89a"), None);
    }

    #[test]
    fn a_share_of_the_votes_fits_whatever_the_votes_are() {
        assert_eq!(percent(u64::MAX, u64::MAX), Some(50));
        assert_eq!((percent(2, 1), percent(0, 0)), (Some(67), None));
    }

    #[test]
    fn an_icon_of_no_size_roblox_has_is_refused() {
        assert!(read_icon(a_picture(WIDEST_ICON)).is_some());
        assert!(read_icon(a_picture(WIDEST_ICON + 1)).is_none());
        let mut heavy = a_picture(1);
        heavy.resize(LARGEST_ICON + 1, 0);
        assert!(read_icon(heavy.clone()).is_none());
        // A card's may be heavier and wider, but not without end.
        assert!(read_wide(heavy.clone()).is_some());
        heavy.resize(LARGEST_PICTURE + 1, 0);
        assert!(read_wide(heavy).is_none());
        assert!(read_wide(a_picture(WIDEST_PICTURE)).is_some() && read_wide(a_picture(WIDEST_PICTURE + 1)).is_none());
    }

    #[test]
    fn nothing_more_is_sent_once_another_profile_is_chosen() {
        let (roblox, kept) = (Roblox { finds: vec![1], ..Default::default() }, Mutex::new(Kept::new()));
        let games = find("a", &kept, SystemTime::now(), &|url| roblox.answer(url)).unwrap();
        let asker = Asker::new(PathBuf::new());
        // Chosen while the first of these is being answered.
        let answer = |url: &str| {
            asker.cancel();
            roblox.answer(url)
        };
        decorate_with(games, &kept, &|url| asker.send(url, &answer), &|_| ());
        let asked = roblox.asked.into_inner().unwrap();
        assert!(asked.len() > 1 && !asked.iter().any(|what| what.starts_with("picture")), "{asked:?}");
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
            { "id": 7, "name": " A\ngame ", "playing": 12, "updated": "1970-01-02T00:00:00.007Z", "rootPlaceId": 70,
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
            root_place: Some(70),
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
    fn pictures_are_kept_until_they_are_old_or_their_game_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (pictures, size) = (dir.path().join("pictures"), (480, 270));
        assert_eq!(kept_pictures(&[1], size, &pictures), (HashMap::new(), vec![1]));
        let pixel = glib::Bytes::from_static(&[255; 4]);
        let png = gdk::MemoryTexture::new(1, 1, gdk::MemoryFormat::R8g8b8a8, &pixel, 4).save_to_png_bytes();
        for universe in [1, 2, 3] {
            keep_picture(universe, size, &png, &pictures);
        }
        // As Cordial 0.37.0 left it, when the cards had the square icon.
        std::fs::write(pictures.join("1-256.png"), &png).unwrap();
        keep_picture(4, size, b"not a picture", &pictures);
        let old = std::time::SystemTime::now() - PICTURE_AGE * 2;
        std::fs::File::options().write(true).open(pictures.join("2-480.jpg")).unwrap().set_modified(old).unwrap();
        // 3 is no longer on a card.
        let (kept, ask) = kept_pictures(&[1, 2, 4], size, &pictures);
        let mut shown: Vec<u64> = kept.into_keys().collect();
        shown.sort_unstable();
        assert_eq!((shown, ask), (vec![1, 2], vec![2, 4]));
        assert!(!pictures.join("3-480.jpg").exists() && !pictures.join("1-256.png").exists());
    }

    #[test]
    fn a_repeated_search_sends_nothing_for_a_minute() {
        let (mut roblox, kept) = (Roblox::default(), Mutex::new(Kept::new()));
        let (first, asked) = roblox.after("Phantom  Forces", &[1], 100, &kept);
        assert_eq!(asked, ["creators 1", "icons 1", "picture 1", "search"]);
        assert_eq!((first[0].creator.as_str(), first[0].verified, first[0].icon.is_some()), ("Maker 1", true, true));
        assert_eq!(roblox.after(" phantom forces ", &[2], 159, &kept), (first.clone(), vec![]));
        // Another word is another search, and the numbers of players go stale. A
        // clock set back says nothing about how long it was.
        for (query, seconds) in [("phantom", 159), ("phantom forces", 160), ("phantom", 100)] {
            assert_eq!(roblox.after(query, &[1], seconds, &kept), (first.clone(), vec!["search".into()]), "{query}");
        }
    }

    #[test]
    fn only_what_is_missing_is_asked_for() {
        let (mut roblox, kept) = (Roblox::default(), Mutex::new(Kept::new()));
        roblox.after("a", &[1, 2, 3], 100, &kept);
        let (games, asked) = roblox.after("ab", &[3, 4, 1], 100, &kept);
        assert_eq!(asked, ["creators 4", "icons 4", "picture 4", "search"]);
        let creators: Vec<_> = games.iter().map(|game| game.creator.as_str()).collect();
        assert_eq!(creators, ["Maker 3", "Maker 4", "Maker 1"]);
        assert!(games.iter().all(|game| game.icon.is_some()));
        assert_eq!(roblox.after("abc", &[4, 2], 100, &kept).1, ["search"]);
        // Where only one of the two is missing, only that is asked for.
        lock(&kept).icons.clear();
        assert_eq!(roblox.after("abcd", &[4], 100, &kept).1, ["icons 4", "picture 4", "search"]);
    }

    #[test]
    fn what_failed_is_asked_for_again() {
        let kept = Mutex::new(Kept::new());
        for broken in ["search", "creators", "icons", "picture"] {
            let mut roblox = Roblox { broken, ..Default::default() };
            *lock(&kept) = Kept::new();
            roblox.after("a", &[1], 100, &kept);
            let asked = roblox.after("a", &[1], 100, &kept).1;
            assert!(asked.iter().any(|what| what.starts_with(broken)), "{broken}: {asked:?}");
        }
    }

    #[test]
    fn a_played_game_the_search_did_not_find_gets_its_players_and_keeps_its_icon() {
        let (roblox, kept) = (Roblox::default(), Mutex::new(Kept::new()));
        let picture = || read_icon(a_picture(1)).unwrap().0;
        keep(&mut lock(&kept).icons, 1, picture());
        let card = Game { universe: 1, creator: "Me".into(), icon: Some(picture()), ..Default::default() };
        let last = Mutex::new(Vec::new());
        let games = vec![card.clone(), Game { universe: 2, ..Default::default() }];
        decorate_with(games, &kept, &|url| roblox.answer(url), &|games| *last.lock().unwrap() = games);
        let last = last.into_inner().unwrap();
        assert_eq!((last[0].players, last[1].players), (Some(7), Some(7)));
        assert!(last[0].icon == card.icon && last[1].icon.is_some());
        // An old number of players is wrong, so no answer must not look like one.
        assert_eq!(details(&[1], &|_| nothing()), None);
        assert_eq!(details(&[1], &|_| says(500, b"{}")), None);
    }

    #[test]
    fn a_slow_picture_holds_back_nothing_else() {
        let (mut roblox, kept) = (Roblox::default(), Mutex::new(Kept::new()));
        roblox.finds = vec![1, 2];
        let games = find("a", &kept, SystemTime::now(), &|url| roblox.answer(url)).unwrap();
        let (tell, told) = mpsc::channel();
        let (told, seen) = (Mutex::new(told), Mutex::new(Vec::new()));
        // Picture 1 does not come before everything else is on the page.
        let slow = |url: &str| {
            if url.ends_with("/1") {
                let next = || told.lock().unwrap().recv_timeout(Duration::from_secs(5));
                while next().is_ok_and(|shown| shown != (true, true)) {}
            }
            roblox.answer(url)
        };
        decorate_with(games, &kept, &slow, &|games| {
            let _ = tell.send((games.iter().all(|game| !game.creator.is_empty()), games[1].icon.is_some()));
            seen.lock().unwrap().push(games);
        });
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen[1].iter().all(|game| !game.creator.is_empty()) && seen[1][0].icon.is_none());
        assert!(seen[2].iter().all(|game| game.icon.is_some()));
    }

    #[test]
    fn one_picture_is_fetched_once() {
        let mut roblox = Roblox { alike: vec![1, 2], ..Default::default() };
        let (games, asked) = roblox.after("a", &[1, 2, 3], 100, &Mutex::new(Kept::new()));
        assert_eq!(asked, ["creators 1,2,3", "icons 1,2,3", "picture 0", "picture 3", "search"]);
        assert!(games.iter().all(|game| game.icon.is_some()));
    }

    #[test]
    fn the_games_kept_are_bounded_and_the_oldest_go_first() {
        let mut list = Vec::new();
        (0..MOST_KEPT as u64 + 5).for_each(|universe| keep(&mut list, universe, ()));
        keep(&mut list, 10, ());
        assert_eq!((list.len(), list[0].0, list[MOST_KEPT - 1].0), (MOST_KEPT, 5, 10));
    }

    #[test]
    fn a_wide_picture_is_found_by_its_game_and_only_on_robloxs_servers() {
        let answer = json!({ "data": [
            { "universeId": 1, "error": null, "thumbnails": [
                { "targetId": 70, "state": "Completed", "imageUrl": "https://tr.rbxcdn.com/a" }] },
            { "universeId": 2, "thumbnails": [
                { "targetId": 1, "state": "Completed", "imageUrl": "https://example.com/b" }] },
            { "universeId": 3, "thumbnails": [] },
            { "universeId": 4, "thumbnails": [{ "targetId": 4, "state": "Pending", "imageUrl": "" }] },
            { "universeId": 5, "thumbnails": [
                { "targetId": 71, "state": "Completed", "imageUrl": "https://tr.rbxcdn.com/broken" }] },
        ] });
        let asked = Mutex::new(Vec::new());
        let fetch = |url: &str| {
            asked.lock().unwrap().push(url.to_owned());
            match url {
                "https://tr.rbxcdn.com/a" => says(200, &a_picture(480)),
                "https://tr.rbxcdn.com/broken" => says(500, b""),
                url if url.contains("?universeIds=1,2,3,4,5,6&") => says(200, answer.to_string().as_bytes()),
                url => panic!("{url}"),
            }
        };
        let found = wide_pictures(&[1, 2, 3, 4, 5, 6], (480, 270), &fetch);
        assert_eq!((found.len(), found[&1].0.width()), (1, 480));
        assert_eq!(asked.into_inner().unwrap().len(), 3);
    }

    #[test]
    fn an_icon_comes_only_from_robloxs_image_servers() {
        let icons = |url: &str| json!({ "data": [{ "targetId": 1, "state": "Completed", "imageUrl": url }] });
        assert!(icon_url(&icons("https://tr.rbxcdn.com/x/150/150/Image/Png/noFilter"), 1).is_some());
        assert_eq!(icon_url(&icons("https://example.com/x"), 1), None);
        assert_eq!(icon_url(&icons("https://tr.rbxcdn.com/x"), 2), None);
    }

    type Said = Result<Answer, Unreachable>;

    fn says(status: u16, body: &[u8]) -> Said {
        Ok(Answer { status, retry_after: None, body: body.to_vec() })
    }

    fn nothing() -> Said {
        Err(Unreachable::Transport { url: String::new(), why: "it took too long".into() })
    }

    #[test]
    fn an_icon_is_asked_for_again_only_after_503_and_once() {
        /// What the server says each time, how often it is asked, and whether that gets an icon.
        type Case = (&'static [fn() -> Said], usize, bool);
        let cases: [Case; 6] = [
            (&[|| says(200, b"icon")], 1, true),
            (&[|| says(503, b""), || says(200, b"icon")], 2, true),
            (&[|| says(503, b""), || says(503, b"")], 2, false),
            (&[|| says(404, b"")], 1, false),
            (&[|| says(429, b"")], 1, false),
            (&[nothing], 1, false),
        ];
        for (i, (says, times, arrives)) in cases.into_iter().enumerate() {
            let asked = AtomicUsize::new(0);
            let icon = image("", &|_| says[asked.fetch_add(1, Relaxed).min(says.len() - 1)]());
            assert_eq!((asked.into_inner(), icon.is_some()), (times, arrives), "case {i}");
        }
    }

    #[test]
    fn a_refusal_says_how_long_to_wait_only_when_that_is_short() {
        let refused = |status, seconds: Option<u64>| {
            let retry_after = seconds.map(Duration::from_secs);
            ask("a", &|_| Ok(Answer { status, retry_after, body: Vec::new() })).unwrap_err()
        };
        assert_eq!(refused(429, Some(5)), Failed::Busy(Duration::from_secs(5)));
        assert_eq!(refused(429, Some(3600)), Failed::NoAnswer);
        assert_eq!(refused(429, None), Failed::NoAnswer);
        assert_eq!(refused(503, Some(5)), Failed::NoAnswer);
        assert_eq!(ask("a", &|_| nothing()), Err(Failed::NoAnswer));
        assert_eq!(ask("a", &|_| says(200, b"<html>")), Err(Failed::NoAnswer));
    }

    #[test]
    fn nothing_is_sent_when_the_profiles_vpn_check_fails() {
        let dir = tempfile::tempdir().unwrap();
        let refuses = cordial_shell::network::NetworkConfig {
            mode: cordial_shell::network::Mode::VpnRequired,
            check: vec!["false".into()],
        };
        cordial_shell::network::save(dir.path(), &refuses).unwrap();
        let refused = Asker::new(dir.path().into());
        assert_eq!(search("anything", &refused), Err(Failed::Vpn));
        assert!(pictures_for(&[13058], (480, 270), dir.path()).is_empty());
        assert_eq!(details_for(&[13058], dir.path()), None);
        // Also when the answer is already here, which another profile does get.
        lock(&KEPT).answers.push(("anything".into(), SystemTime::now(), Vec::new()));
        assert!(is_kept("Anything") && !is_kept("anything else"));
        assert_eq!(search("Anything", &refused), Err(Failed::Vpn));
        let free = Asker::new(tempfile::tempdir().unwrap().path().into());
        assert_eq!(search("Anything", &free), Ok(Vec::new()));
        // A check that has not finished is not one that passed.
        free.checking.store(true, SeqCst);
        assert_eq!(search("Anything", &free), Err(Failed::Checking));
        free.checking.store(false, SeqCst);
        free.cancel();
        assert_eq!(search("Anything", &free), Err(Failed::NoAnswer));
    }

    #[test]
    fn a_vpn_check_that_hangs_fails_and_does_not_block_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let checks_with = |check: &[&str]| {
            let check = check.iter().map(|arg| arg.to_string()).collect();
            network::save(dir.path(), &network::NetworkConfig { mode: network::Mode::VpnRequired, check }).unwrap();
        };
        // Here already, so that the search which is let through sends nothing.
        lock(&KEPT).answers.push(("slow".into(), SystemTime::now(), Vec::new()));
        let mut asker = Asker::new(dir.path().into());
        checks_with(&["sleep", "30"]);
        asker.limit = Duration::from_millis(50);
        assert_eq!(search("slow", &asker), Err(Failed::Vpn));
        assert_eq!(search("slow", &asker), Err(Failed::Vpn));
        checks_with(&["true"]);
        asker.limit = CHECK_LIMIT;
        assert_eq!(search("slow", &asker), Ok(Vec::new()));
    }

    #[test]
    fn player_counts_are_grouped() {
        assert_eq!([0, 999, 1000, 38699, 1234567].map(grouped), ["0", "999", "1,000", "38,699", "1,234,567"]);
    }
}
