use super::sign_in::{sign_in_with, signed_out_with};
use super::*;
use std::cell::{Cell, RefCell};

/// A keyring that can be locked, or refuse to save one kind.
#[derive(Default)]
struct Fake {
    items: RefCell<HashMap<String, String>>,
    locked: Cell<bool>,
    refuses: Cell<Option<Kind>>,
}

impl Fake {
    fn holding(kind: Kind, body: &str) -> Fake {
        Fake { items: HashMap::from([(kind.name().to_string(), encode_keyring(body))]).into(), ..Fake::default() }
    }

    fn ask(&self, request: Ask) -> Answer {
        if self.locked.get() {
            return Err("locked".into());
        }
        match request {
            Ask::Read(attrs) => return Ok(self.items.borrow().get(&attrs["store"]).cloned()),
            Ask::Write { attrs, .. } if self.refuses.get().is_some_and(|kind| kind.name() == attrs["store"]) => {
                return Err("refused".into());
            }
            Ask::Write { attrs, body, .. } => self.items.borrow_mut().insert(attrs["store"].clone(), body),
            Ask::Remove(attrs) => self.items.borrow_mut().remove(&attrs["store"]),
            Ask::Move(_) => return Ok(None),
            Ask::Usable | Ask::List(_) => unreachable!(),
        };
        Ok(None)
    }
}

fn no_keyring(_: Ask) -> Answer {
    panic!("files were chosen, so the keyring is not asked")
}

fn login() -> Login {
    Login { session: "FAKE-NEW".into(), user_id: 34, username: "fake_name".into(), display_name: "Fake".into() }
}

fn saved(store: Store, dir: &Path, kind: Kind, ask: &dyn Fn(Ask) -> Answer) -> Option<String> {
    let request = SnapshotRequest { store, profile_dir: dir, kind, max_bytes: 4096 };
    snapshot_with(request, |attrs| read_keyring_with(ask, attrs)).map(|bytes| String::from_utf8(bytes).unwrap())
}

const SIGNED_IN: &str = "# header\n.roblox.com\tGuestData=1; .ROBLOSECURITY=FAKE-OLD\n";
const SIGNED_OUT: &str = "# header\n.roblox.com\tGuestData=1; RBXEventTrackerV2=device\n";

#[test]
fn only_a_profile_that_is_certainly_signed_out_is_one() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let file = |body: Option<&str>| {
        let path = dir.join("cookies");
        body.map_or_else(|| drop(std::fs::remove_file(&path)), |body| std::fs::write(&path, body).unwrap());
    };
    let keyring = |fake: &Fake| signed_out_with(Store::Keyring, false, dir, &|a| fake.ask(a));
    let (empty, held) = (Fake::default(), Fake::holding(Kind::Cookies, SIGNED_IN));
    let locked = Fake { locked: true.into(), ..Fake::default() };

    for (body, chosen, fallback) in [
        (None, true, true),
        (Some(""), true, true),
        // Somebody has used this profile with a keyring that is not here now.
        (Some(SIGNED_OUT), true, false),
        (Some(SIGNED_IN), false, false),
    ] {
        file(body);
        assert_eq!(signed_out_with(Store::File, true, dir, &no_keyring), chosen, "{body:?}");
        assert_eq!(signed_out_with(Store::File, false, dir, &no_keyring), fallback, "{body:?}");
        assert_eq!(keyring(&empty), chosen, "{body:?}");
        // The marker is a sign-out the keyring missed. Nothing else outranks it.
        assert_eq!(keyring(&held), body == Some(""), "{body:?}");
        assert_eq!(keyring(&locked), body == Some(""), "a keyring that does not answer: {body:?}");
    }
    file(None);
    assert!(keyring(&Fake::holding(Kind::Cookies, SIGNED_OUT)));
    assert!(!signed_out_with(Store::None, false, dir, &no_keyring), "nothing could be saved there");
    // A window size, or anything else a used profile has.
    std::fs::write(dir.join("window"), "{}").unwrap();
    assert!(!signed_out_with(Store::File, false, dir, &no_keyring));
}

/// Signed in inside the macOS client, which Cordial's own store knows nothing of.
#[test]
fn a_profile_the_macos_client_has_used_is_never_certain() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let empty = Fake::default();
    let everywhere = || {
        [
            signed_out_with(Store::File, true, dir, &no_keyring),
            signed_out_with(Store::Keyring, false, dir, &|a| empty.ask(a)),
        ]
    };
    assert_eq!(everywhere(), [true, true]);
    std::fs::create_dir_all(dir.join("rosemary/prefix")).unwrap();
    assert_eq!(everywhere(), [false, false]);
    std::fs::write(dir.join("cookies"), "").unwrap();
    assert_eq!(everywhere(), [false, false], "a sign-out in the Android client says nothing about it");
}

/// No client started after the sign-in, and the keyring is locked the next time.
#[test]
fn a_login_in_a_locked_keyring_is_not_an_unused_profile() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let fake = Fake::default();
    assert!(signed_out_with(Store::File, false, dir, &no_keyring));
    sign_in_with(Store::Keyring, false, dir, &login(), &|a| fake.ask(a)).unwrap();
    assert!(!signed_out_with(Store::File, false, dir, &no_keyring));
}

#[test]
fn a_new_login_keeps_the_device_and_drops_nothing_else() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let more = "auth.roblox.com\tGuestData=1\nroblox.com\t.ROBLOSECURITY=; a=b\n";
    std::fs::write(dir.join("cookies"), format!("{SIGNED_OUT}{more}")).unwrap();
    sign_in_with(Store::File, true, dir, &login(), &no_keyring).unwrap();
    let cookies = saved(Store::File, dir, Kind::Cookies, &no_keyring).unwrap();
    let lines: Vec<&str> = cookies.lines().skip(1).collect();
    assert_eq!(
        lines,
        [".roblox.com\tGuestData=1; RBXEventTrackerV2=device; .ROBLOSECURITY=FAKE-NEW", "auth.roblox.com\tGuestData=1"]
    );
}

#[test]
fn a_login_already_there_is_never_replaced() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    let held = Fake::holding(Kind::Cookies, SIGNED_IN);
    assert!(sign_in_with(Store::Keyring, false, dir, &login(), &|a| held.ask(a)).is_err());
    assert_eq!(saved(Store::Keyring, dir, Kind::Cookies, &|a| held.ask(a)).as_deref(), Some(SIGNED_IN));
    assert_eq!(saved(Store::Keyring, dir, Kind::Identity, &|a| held.ask(a)), None);

    std::fs::write(dir.join("cookies"), SIGNED_IN).unwrap();
    assert!(sign_in_with(Store::File, true, dir, &login(), &no_keyring).is_err());
    assert_eq!(std::fs::read_to_string(dir.join("cookies")).unwrap(), SIGNED_IN);
    assert!(!dir.join("identity").exists());
}

#[test]
fn half_a_login_is_not_left_behind() {
    let scratch = tempfile::tempdir().unwrap();
    for refused in [Kind::Identity, Kind::Cookies] {
        let fake = Fake { refuses: Some(refused).into(), ..Fake::default() };
        assert!(sign_in_with(Store::Keyring, false, scratch.path(), &login(), &|a| fake.ask(a)).is_err());
        assert!(fake.items.borrow().is_empty(), "{refused:?}");
        assert!(signed_out_with(Store::Keyring, false, scratch.path(), &|a| fake.ask(a)));
        // And with the keyring locked by the next try, where only an unused profile will do.
        assert!(signed_out_with(Store::File, false, scratch.path(), &no_keyring), "{refused:?}");
    }
}

/// A deleted profile's items are still owed a sign-out. The launch after this one
/// must not take the new login for them.
#[test]
fn a_new_login_outlasts_what_a_deleted_profile_owed() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("again");
    owe_sign_out(&dir, Kind::Cookies).unwrap();
    owe_sign_out(&dir, Kind::Identity).unwrap();
    std::fs::create_dir(&dir).unwrap();
    let old = Fake::holding(Kind::Cookies, SIGNED_IN);
    let ask = |a: Ask| old.ask(a);
    assert!(signed_out_with(Store::Keyring, false, &dir, &ask));
    sign_in_with(Store::Keyring, false, &dir, &login(), &ask).unwrap();
    let cookies = load_with(Store::Keyring, &dir, Kind::Cookies, &ask).unwrap();
    assert!(cookies.contains("FAKE-NEW") && !cookies.contains("FAKE-OLD"));
    assert!(load_with(Store::Keyring, &dir, Kind::Identity, &ask).is_some());
}
