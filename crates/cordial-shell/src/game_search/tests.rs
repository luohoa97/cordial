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
