use super::*;
use std::cell::{Cell, RefCell};

const HASH: &str = "30DAY-0123456789";

/// What came of one round, what was asked for in it, and the seconds waited.
struct Round {
    got: Option<Files>,
    asked: Vec<String>,
    waited: Vec<u64>,
}

impl Round {
    fn signed_in(&self) -> usize {
        self.asked.iter().filter(|url| url.ends_with("signed in")).count()
    }
}

/// `answer` gets the address and how often it was asked for before.
fn files_from(kept: &Path, answer: impl Fn(&str, usize) -> Option<Vec<u8>>) -> Round {
    let (asked, waited) = (RefCell::new(Vec::<String>::new()), RefCell::new(Vec::new()));
    let ask = |url: String| {
        let before = asked.borrow().iter().filter(|known| **known == url).count();
        let body = answer(&url, before);
        asked.borrow_mut().push(url);
        body
    };
    let transport = Transport {
        public: &|url| ask(url.to_owned()),
        signed_in: &|user| ask(format!("avatar-3d of {user}, signed in")),
        wait: &|time| waited.borrow_mut().push(time.as_secs()),
    };
    let got = files(kept, 7, &transport);
    Round { got, asked: asked.take(), waited: waited.take() }
}

/// Like Roblox, with `picture` as the address of the public picture.
fn roblox(url: &str, picture: &str) -> Option<Vec<u8>> {
    let made = model::made_up::files(6);
    let json = |v: Value| Some(v.to_string().into_bytes());
    match url {
        "https://thumbnails.roblox.com/v1/users/avatar?userIds=7&size=720x720&format=Png&isCircular=false" => {
            json(serde_json::json!({ "data": [{ "targetId": 7, "state": "Completed", "imageUrl": picture }] }))
        }
        "avatar-3d of 7, signed in" => json(
            serde_json::json!({ "targetId": 7, "state": "Completed", "imageUrl": "https://t0.rbxcdn.com/about" }),
        ),
        "https://t0.rbxcdn.com/about" => json(serde_json::json!({
            "obj": "30DAY-obj-obj-obj", "mtl": "30DAY-mtl-mtl-mtl", "textures": [HASH],
        })),
        url if url.ends_with("/30DAY-obj-obj-obj") => Some(made.obj),
        url if url.ends_with("/30DAY-mtl-mtl-mtl") => Some(made.mtl),
        url if url.ends_with(HASH) => Some(made.textures[0].1.clone()),
        _ => None,
    }
}

/// As if the last signed-in round had been this long ago.
fn age(kept: &Path, ago: Duration) {
    let stamp = std::fs::File::options().write(true).open(kept.with_extension("asked")).unwrap();
    stamp.set_modified(SystemTime::now() - ago).unwrap();
}

#[test]
fn the_login_is_used_for_a_new_character_and_not_for_a_known_one() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("character/default.avatar");
    let round = |picture| files_from(&kept, |url, _| roblox(url, picture));
    let first = round("one");
    assert_eq!(first.got, Some(model::made_up::files(6)));
    assert!(model::read(first.got.as_ref().unwrap()).is_some());
    assert_eq!(first.signed_in(), 1);
    // The only thing asked with the login is the address of the 3D files.
    assert!(first.asked.iter().all(|url| url.contains("avatar-3d") == url.ends_with("signed in")));
    let again = round("one");
    assert_eq!((&again.got, again.signed_in()), (&first.got, 0));

    // Changed: asked again, once, and not right after the last time.
    let soon = round("two");
    assert_eq!((&soon.got, soon.signed_in()), (&first.got, 0));
    age(&kept, BETWEEN);
    for signed_in in [1, 0] {
        let later = round("two");
        assert_eq!((&later.got, later.signed_in()), (&first.got, signed_in));
    }

    // No answer at all: the copy, and the login stays here.
    let silent = files_from(&kept, |_, _| None);
    assert_eq!((&silent.got, silent.signed_in()), (&first.got, 0));
    // Another account in the same profile does not get it.
    assert!(load(&kept, 8).is_none());
    // The copy and the stamp.
    assert_eq!(std::fs::read_dir(kept.parent().unwrap()).unwrap().count(), 2);
}

#[test]
fn a_round_that_failed_is_not_repeated_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("kept");
    let round =
        |kept: &Path| files_from(kept, |url, _| if url.contains("avatar-3d") { None } else { roblox(url, "one") });
    for (ago, signed_in) in [(None, 1), (None, 0), (Some(BETWEEN - Duration::from_secs(60)), 0), (Some(BETWEEN), 1)]
    {
        if let Some(ago) = ago {
            age(&kept, ago);
        }
        let failed = round(&kept);
        assert_eq!((&failed.got, failed.signed_in()), (&None, signed_in), "{ago:?}");
    }
    // Set an hour ahead and back again.
    let stamp = std::fs::File::options().write(true).open(kept.with_extension("asked")).unwrap();
    stamp.set_modified(SystemTime::now() + Duration::from_secs(3600)).unwrap();
    assert_eq!(round(&kept).signed_in(), 1);
    // Nowhere to write it down: not asked at all.
    std::fs::write(dir.path().join("file"), "").unwrap();
    assert_eq!(round(&dir.path().join("file/kept")).signed_in(), 0);
}

/// For looking at the launcher without a login or a network:
/// `CORDIAL_TEST_AVATAR` is a folder with `avatar.obj`, `avatar.mtl` and the
/// textures, `CORDIAL_TEST_KEPT` the file to write and `CORDIAL_TEST_USER`
/// whose it is.
#[test]
#[ignore = "needs a real avatar, which must never be in the repository"]
fn keep_a_copy_from_a_folder() {
    let path = |name| std::path::PathBuf::from(std::env::var_os(name).unwrap());
    let from = path("CORDIAL_TEST_AVATAR");
    let file = |name: &str| std::fs::read(from.join(name)).unwrap();
    let textures = std::fs::read_dir(&from)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| !name.starts_with("avatar.") && !name.ends_with(".json"))
        .map(|name| (name.clone(), file(&name)))
        .collect();
    let files = Files { obj: file("avatar.obj"), mtl: file("avatar.mtl"), textures };
    assert!(model::read(&files).is_some());
    let user = std::env::var("CORDIAL_TEST_USER").unwrap().parse().unwrap();
    save(&path("CORDIAL_TEST_KEPT"), user, "", &files).unwrap();
}

#[test]
fn it_waits_for_a_character_in_the_making_and_not_for_ever() {
    let dir = tempfile::tempdir().unwrap();
    // How often it is pending, the waits, and how often it is asked for.
    for (times, waits, signed_in) in [(2, &[2, 4][..], 3), (usize::MAX, &[2, 4, 8][..], 4)] {
        let round = files_from(&dir.path().join(times.to_string()), |url, before| {
            if url.contains("avatar-3d") && before < times {
                Some(br#"{ "targetId": 7, "state": "Pending", "imageUrl": "" }"#.to_vec())
            } else {
                roblox(url, "one")
            }
        });
        assert_eq!(round.got.is_some(), times == 2);
        assert_eq!((&round.waited[..], round.signed_in()), (waits, signed_in));
    }
}

#[test]
fn only_a_picture_in_the_making_is_asked_for_again() {
    let entry = |state| format!(r#"{{ "data": [{{ "targetId": 7, "state": "{state}", "imageUrl": "one" }}] }}"#);
    for (answer, waits, address) in [
        (entry("Pending"), 3, None),
        (entry("Completed"), 0, Some("one")),
        (entry("Blocked"), 0, None),
        (r#"{ "data": [] }"#.to_owned(), 0, None),
    ] {
        let waited = Cell::new(0);
        let got = picture(7, &|_| Some(answer.clone().into_bytes()), &|_| waited.set(waited.get() + 1));
        assert_eq!((got.as_deref(), waited.get()), (address, waits), "{answer}");
    }
}

#[test]
fn a_strange_answer_is_no_character() {
    let dir = tempfile::tempdir().unwrap();
    let answers = [
        ("avatar-3d", "{}"),
        ("avatar-3d", "not json"),
        ("avatar-3d", r#"{"state":"Blocked"}"#),
        ("avatar-3d", r#"{"state":"Completed","imageUrl":"https://example.com/about"}"#),
        ("about", "[]"),
        ("about", r#"{"obj":"../../../../etc/passwd","mtl":"30DAY-mtl-mtl-mtl","textures":[]}"#),
        ("about", r#"{"obj":"30DAY-obj-obj-obj","mtl":"30DAY-mtl-mtl-mtl","textures":[1]}"#),
        ("30DAY-obj", "\x1f\u{8b}"),
    ];
    for (n, (path, answer)) in answers.into_iter().enumerate() {
        // The last is the start of a gzip and nothing after it.
        let body = if path == "30DAY-obj" { vec![0x1f, 0x8b] } else { answer.as_bytes().to_vec() };
        // Each its own, or only the first would be asked for.
        let kept = dir.path().join(n.to_string());
        let round =
            files_from(&kept, |url, _| if url.contains(path) { Some(body.clone()) } else { roblox(url, "one") });
        assert_eq!(round.got, None, "{answer}");
        assert!(!kept.exists());
    }
}

#[test]
fn only_robloxs_servers_are_asked() {
    assert!(is_robloxs("https://t3.rbxcdn.com/30DAY-x"));
    for bad in [
        "http://t3.rbxcdn.com/x",
        "https://rbxcdn.com.example.com/x",
        "https://example.com/.rbxcdn.com",
        "https://example.com?.rbxcdn.com/",
        "https://a@evil.example#.rbxcdn.com/",
        "https://t3.rbxcdn.com:8080/x",
        "",
    ] {
        assert!(!is_robloxs(bad), "{bad}");
    }
    assert_eq!(address(HASH).as_deref(), Some("https://t4.rbxcdn.com/30DAY-0123456789"));
    for bad in ["", "short", "30DAY-0123456789/..", "30DAY-0123456789?a=b", &"a".repeat(129)] {
        assert_eq!(address(bad), None, "{bad}");
    }
}

#[test]
fn nothing_is_kept_for_a_profile_deleted_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("default");
    let round = files_from(&folder.join("avatar"), |url, _| {
        if url.ends_with("-obj-obj-obj") {
            std::fs::remove_dir_all(&folder).unwrap();
        }
        roblox(url, "one")
    });
    assert!(round.got.is_some() && !folder.exists());
}

#[test]
fn a_damaged_copy_is_no_copy() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("kept");
    save(&kept, 7, "one", &model::made_up::files(6)).unwrap();
    let whole = std::fs::read(&kept).unwrap();
    assert!(load(&kept, 7).is_some());
    for bad in [&whole[..whole.len() - 1], &whole[..30], b"", b"{}\n"] {
        std::fs::write(&kept, bad).unwrap();
        assert!(load(&kept, 7).is_none());
    }
    let huge = br#"{"schema":1,"user":7,"picture":"","obj":18446744073709551615,"mtl":1,"textures":[]}"#;
    std::fs::write(&kept, [huge, &b"\nabc"[..]].concat()).unwrap();
    assert!(load(&kept, 7).is_none());
}
