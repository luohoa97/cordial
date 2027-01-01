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

use cordial_shell::i18n::noop;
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
/// Trying sooner than it says is no use.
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

/// The reason to show, in English, for a game that cannot be played. One for sale can be:
/// Roblox sells it on the way in.
fn why_not(game: &Playability) -> Option<&'static str> {
    match game.status.as_str() {
        _ if game.is_playable => None,
        "PurchaseRequired" => None,
        "DeviceRestricted" => Some(noop("Not on this device")),
        status if status.starts_with("InsufficientPermission") || status.ends_with("Private") => Some(noop("Private")),
        status if status.starts_with("ContextualPlayability") => Some(noop("Restricted by Roblox")),
        _ => Some(noop("Not available")),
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
mod tests;
