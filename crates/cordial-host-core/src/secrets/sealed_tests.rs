use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use super::keyring::encode_keyring;
use super::sealed::{handle, present, without_key, Key};
use super::sign_in::signed_out_with;
use super::*;
use crate::scratch;

const LOGIN: &str = "roblox.com\t.ROBLOSECURITY=fake\n";
const NEWER: &str = "roblox.com\t.ROBLOSECURITY=newer\n";
const SIGNED_OUT: &str = "roblox.com\tGuestData=UserID=-1\n";

fn key(byte: u8) -> Key {
    Key::new(vec![byte; 64]).ok().unwrap()
}

/// A Secret Service, with what can go wrong with it.
#[derive(Default)]
struct Keyring {
    items: RefCell<Vec<(HashMap<String, String>, String)>>,
    keeps: Cell<bool>,
}

impl Keyring {
    fn holding(dir: &Path, bodies: &[(Kind, &str)]) -> Keyring {
        let keyring = Keyring::default();
        for (kind, body) in bodies {
            keyring.put(attributes(dir, *kind), encode_keyring(body));
        }
        keyring
    }

    /// As a service may, with an attribute of its own.
    fn put(&self, mut attrs: HashMap<String, String>, body: String) {
        self.items.borrow_mut().retain(|(held, _)| !attrs.iter().all(|(k, v)| held.get(k) == Some(v)));
        attrs.insert("service:id".to_string(), "7".to_string());
        self.items.borrow_mut().push((attrs, body));
    }

    fn ask(&self, request: Ask) -> Answer {
        let matching = |wanted: &HashMap<String, String>| -> Vec<_> {
            let items = self.items.borrow();
            items.iter().filter(|(held, _)| wanted.iter().all(|(k, v)| held.get(k) == Some(v))).cloned().collect()
        };
        match request {
            Ask::Usable | Ask::Move(_) => Ok(None),
            Ask::Read(wanted) => Ok(matching(&wanted).into_iter().next().map(|(_, body)| body)),
            Ask::List(wanted) => Ok(Some(serde_json::to_string(&matching(&wanted)).unwrap())),
            Ask::Write { attrs, body, .. } => {
                self.put(attrs, body);
                Ok(None)
            }
            Ask::Remove(_) if self.keeps.get() => Err("it will not delete".to_string()),
            Ask::Remove(wanted) => {
                let gone = matching(&wanted);
                self.items.borrow_mut().retain(|item| !gone.contains(item));
                Ok(None)
            }
        }
    }

    fn len(&self) -> usize {
        self.items.borrow().len()
    }
}

fn sealed_file(dir: &Path) -> PathBuf {
    let mut found = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path());
    found.find(|p| p.extension().is_some_and(|e| e == "sealed")).expect("an encrypted file")
}

#[test]
fn a_login_moves_out_of_the_keyring_whole_and_survives_the_next_launch() {
    let dir = scratch("sealed-move");
    let keyring = Keyring::holding(&dir, &[(Kind::Cookies, LOGIN), (Kind::Identity, "{}"), (Kind::WebCookies, "[]")]);
    keyring.put(engine_attributes(&dir, 1, Some("Token")), "a=b\nc".to_string());
    let elsewhere = Path::new("/another/profile");
    keyring.put(attributes(elsewhere, Kind::Cookies), encode_keyring("not this one's"));
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));

    for _launch in 0..2 {
        assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(LOGIN));
        assert_eq!(keyring.len(), 1, "only the other profile's is left");
        assert_eq!(load_with(Store::Keyring, &dir, Kind::Identity, &ask).as_deref(), Some("{}"));
        assert_eq!(ask(Ask::Read(engine_attributes(&dir, 1, Some("Token")))), Ok(Some("a=b\nc".to_string())));
        assert_eq!(ask(Ask::Read(engine_attributes(&dir, 2, Some("Token")))), Ok(None));
    }

    let path = sealed_file(&dir);
    let on_disk = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
    let hex = encode_keyring(".ROBLOSECURITY");
    let hex = hex.rsplit(':').next().unwrap();
    for plain in ["ROBLOSECURITY", hex, "cookies", "Token"] {
        assert!(!on_disk.contains(plain), "{plain} is readable");
    }
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o177, 0);
}

#[test]
fn looking_moves_nothing() {
    let dir = scratch("sealed-look");
    let keyring = Keyring::holding(&dir, &[(Kind::Cookies, LOGIN)]);
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));
    let request = SnapshotRequest { store: Store::Keyring, profile_dir: &dir, kind: Kind::Cookies, max_bytes: 4096 };
    let seen = snapshot_with(request, |attrs| read_keyring_with(&ask, attrs));
    assert_eq!(seen.as_deref(), Some(LOGIN.as_bytes()));
    assert!(!present(&dir) && keyring.len() == 1);
}

#[test]
fn nothing_leaves_the_keyring_before_the_file_holds_it() {
    let dir = scratch("sealed-refused");
    let keyring = Keyring::holding(&dir, &[(Kind::Cookies, LOGIN)]);
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));
    // The temporary file cannot be made, as on a full disk.
    ask(Ask::Move(dir.display().to_string())).unwrap();
    let name = sealed_file(&dir);
    std::fs::remove_file(&name).unwrap();
    keyring.put(attributes(&dir, Kind::Cookies), encode_keyring(LOGIN));
    let blocked = dir.join(format!("{}.new", name.file_name().unwrap().to_str().unwrap()));
    std::fs::create_dir(&blocked).unwrap();

    assert!(ask(Ask::Move(dir.display().to_string())).is_err());
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(LOGIN), "still signed in");
    assert_eq!(keyring.len(), 1);

    std::fs::remove_dir(blocked).unwrap();
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(LOGIN));
    assert_eq!(keyring.len(), 0, "and the next launch finishes it");
}

#[test]
fn a_move_that_stops_half_way_is_finished_later() {
    let dir = scratch("sealed-half");
    let keyring = Keyring::holding(&dir, &[(Kind::Cookies, LOGIN), (Kind::Identity, "{}")]);
    keyring.keeps.set(true);
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(LOGIN));
    assert!(present(&dir) && keyring.len() == 2);
    keyring.keeps.set(false);
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(LOGIN));
    assert_eq!(keyring.len(), 0);
}

#[test]
fn the_file_does_not_get_ahead_of_an_item_that_cannot_be_deleted() {
    let dir = scratch("sealed-stale");
    let keyring = Keyring::holding(&dir, &[(Kind::Cookies, LOGIN)]);
    keyring.keeps.set(true);
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));
    assert!(save_with(Store::Keyring, &dir, Kind::Cookies, NEWER, &ask).is_err());
    let empty = Keyring::default();
    let file = |request| handle(&key, request, &|request| empty.ask(request));
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &file).as_deref(), Some(LOGIN));
    keyring.keeps.set(false);
    save_with(Store::Keyring, &dir, Kind::Cookies, NEWER, &ask).unwrap();
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(NEWER));
}

#[test]
fn a_keyring_login_made_since_wins_and_a_signed_out_jar_does_not() {
    let dir = scratch("sealed-older-cordial");
    let keyring = Keyring::holding(&dir, &[(Kind::Cookies, LOGIN)]);
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));
    load_with(Store::Keyring, &dir, Kind::Cookies, &ask);
    // An older Cordial, which sees nobody signed in and saves that.
    keyring.put(attributes(&dir, Kind::Cookies), encode_keyring(SIGNED_OUT));
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(LOGIN));
    assert_eq!(keyring.len(), 0);
    keyring.put(attributes(&dir, Kind::Cookies), encode_keyring(NEWER));
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(NEWER));
}

#[test]
fn signing_out_removes_both_copies() {
    let dir = scratch("sealed-out");
    let keyring = Keyring::holding(&dir, &[(Kind::Cookies, LOGIN)]);
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));
    save_with(Store::Keyring, &dir, Kind::Identity, "{}", &ask).unwrap();
    keyring.put(attributes(&dir, Kind::Cookies), encode_keyring(LOGIN));
    erase_with(Store::Keyring, &dir, Kind::Cookies, &ask).unwrap();
    assert_eq!(keyring.len(), 0);
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask), None);
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Identity, &ask).as_deref(), Some("{}"));
    erase_with(Store::Keyring, &dir, Kind::Identity, &ask).unwrap();
    assert!(!present(&dir), "an empty file is not kept");
}

#[test]
fn without_the_key_the_login_is_neither_lost_nor_put_in_plaintext() {
    let dir = scratch("sealed-shut");
    let keyring = Keyring::holding(&dir, &[(Kind::Cookies, LOGIN)]);
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));
    let shut = |request| without_key("no portal", request, &|request| keyring.ask(request));
    // Nothing encrypted yet: the keyring, as before.
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &shut).as_deref(), Some(LOGIN));
    load_with(Store::Keyring, &dir, Kind::Cookies, &ask);

    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &shut), None);
    assert!(!signed_out_with(Store::Keyring, false, &dir, &shut), "a sign-in must not be offered over it");
    // The keyring gone as well. Automatic would be a plaintext file otherwise.
    let locked = || Err("the desktop keyring is locked".to_string());
    assert_eq!(decide("auto", &dir.join("cookies"), locked).0, Store::None);
    assert_eq!(decide("file", &dir.join("cookies"), locked).0, Store::File, "asked for");
    std::fs::write(dir.join("cookies"), "").unwrap();
    assert!(!signed_out_with(Store::File, false, &dir, &shut));
    std::fs::remove_file(dir.join("cookies")).unwrap();

    // The client's signed-out jar goes to the keyring, and the login outlives it.
    save_with(Store::Keyring, &dir, Kind::Cookies, SIGNED_OUT, &shut).unwrap();
    assert!(!signed_out_with(Store::Keyring, false, &dir, &shut), "nor at the launch after that");
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(LOGIN));

    // A sign-out is remembered until the file can be opened.
    assert!(erase_with(Store::Keyring, &dir, Kind::Cookies, &shut).is_err());
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask), None);
    assert!(!present(&dir) && !dir.join("cookies").exists());
}

#[test]
fn another_key_has_a_file_of_its_own() {
    let dir = scratch("sealed-two-keys");
    let keyring = Keyring::default();
    let (one, two) = (key(1), key(2));
    let first = |request| handle(&one, request, &|request| keyring.ask(request));
    let second = |request| handle(&two, request, &|request| keyring.ask(request));
    save_with(Store::Keyring, &dir, Kind::Cookies, LOGIN, &first).unwrap();
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &second), None);
    save_with(Store::Keyring, &dir, Kind::Cookies, NEWER, &second).unwrap();
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &first).as_deref(), Some(LOGIN));
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &second).as_deref(), Some(NEWER));
}

#[test]
fn a_damaged_file_is_refused_and_does_not_stop_the_next_sign_in() {
    let dir = scratch("sealed-damaged");
    let keyring = Keyring::default();
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));
    save_with(Store::Keyring, &dir, Kind::Cookies, LOGIN, &ask).unwrap();
    let path = sealed_file(&dir);
    let good = std::fs::read(&path).unwrap();
    // The header, the salt, the nonce, the body and the tag.
    for at in [0, 20, 50, 70, good.len() - 1] {
        let mut bad = good.clone();
        bad[at] ^= 1;
        std::fs::write(&path, bad).unwrap();
        assert!(ask(Ask::Read(attributes(&dir, Kind::Cookies))).is_err(), "byte {at}");
    }
    std::fs::write(&path, &good[..30]).unwrap();
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask), None);
    save_with(Store::Keyring, &dir, Kind::Cookies, NEWER, &ask).unwrap();
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(NEWER));
    assert!(path.with_extension("damaged").exists());
}

#[test]
fn a_secret_too_short_to_be_one_is_refused() {
    assert!(Key::new(Vec::new()).is_err());
    assert!(Key::new(vec![1; 15]).is_err());
}

/// The real portal. Only for a scratch keyring in a sandbox of its own, as ADR-099
/// describes: it stores and deletes items.
#[test]
#[ignore = "needs /.flatpak-info, a scratch keyring and a Secret portal"]
fn the_real_portal_opens_the_file_again() {
    let dir = PathBuf::from(std::env::var_os("CORDIAL_SEALED_TEST_DIR").expect("CORDIAL_SEALED_TEST_DIR"));
    usable().unwrap();
    match std::env::var("CORDIAL_SEALED_TEST_STEP").as_deref() {
        Ok("save") => save(Store::Keyring, &dir, Kind::Cookies, LOGIN).unwrap(),
        Ok("erase") => erase(Store::Keyring, &dir, Kind::Cookies).unwrap(),
        _ => assert_eq!(load(Store::Keyring, &dir, Kind::Cookies).as_deref(), Some(LOGIN)),
    }
    println!("encrypted: {}", present(&dir));
}

#[test]
fn web_windows_used_without_the_key_do_not_replace_the_stored_ones() {
    const MINE: &str = r#"{"schema":1,"account":7,"cookies":["kept"]}"#;
    const NOBODY: &str = r#"{"schema":1,"account":null,"cookies":[]}"#;
    let dir = scratch("sealed-web-nobody");
    let keyring = Keyring::holding(&dir, &[(Kind::WebCookies, MINE)]);
    let key = key(1);
    let ask = |request| handle(&key, request, &|request| keyring.ask(request));
    let shut = |request| without_key("no portal", request, &|request| keyring.ask(request));
    load_with(Store::Keyring, &dir, Kind::WebCookies, &ask);
    save_with(Store::Keyring, &dir, Kind::WebCookies, NOBODY, &shut).unwrap();
    assert_eq!(load_with(Store::Keyring, &dir, Kind::WebCookies, &ask).as_deref(), Some(MINE));
    assert_eq!(keyring.len(), 0);
}
