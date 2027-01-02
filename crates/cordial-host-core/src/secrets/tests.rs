use super::choice::change_with;
use super::*;
use crate::scratch;
use std::os::unix::fs::PermissionsExt;

/// What the probe says, for a test that must not depend on the machine it
/// runs on.
fn present() -> Result<(), String> {
    Ok(())
}

fn locked() -> Result<(), String> {
    Err("the desktop keyring is locked".to_string())
}

#[test]
fn the_setting_decides_and_says_which() {
    // The three answers a user can give, and the one they can give by
    // mistake. `keyring` is the only one that is allowed to end in nothing
    // being saved, and even that says so rather than failing.
    assert_eq!(decide("", Path::new("/profiles/default/cookies"), present).0, Store::Keyring);
    assert_eq!(decide("auto", Path::new("/profiles/default/cookies"), present).0, Store::Keyring);
    // And `file` never asks the bus at all: a user who has said they do not
    // want a keyring should not pay a round trip to be told so.
    assert_eq!(
        decide("file", Path::new("/profiles/default/cookies"), || unreachable!(
            "the file store must not touch the bus"
        ))
        .0,
        Store::File
    );
    assert!(decide("file", Path::new("/profiles/default/cookies"), present).1.contains("plaintext"));
    assert_eq!(decide("nonsense", Path::new("/profiles/default/cookies"), present).0, Store::File);
    assert!(decide("nonsense", Path::new("/profiles/default/cookies"), present).1.contains("not one of"));
}

#[test]
fn a_locked_keyring_is_the_ordinary_case_and_never_an_error() {
    // With auto-login the login keyring is never unlocked, so this is a normal
    // state, and finding out on a real keyring would mean locking somebody's.
    // It must degrade and warn, never fail or prompt.
    let (store, line) = decide("auto", Path::new("/profiles/default/cookies"), locked);
    assert_eq!(store, Store::File, "a locked keyring must not cost the user their session");
    assert!(line.contains("locked"), "and must say why: {line}");
    assert!(line.contains("0600"), "and where the session went instead: {line}");

    // Only somebody who explicitly asked for keyring-or-nothing gets
    // nothing, and even they are told rather than left to notice.
    let (store, line) = decide("keyring", Path::new("/profiles/default/cookies"), locked);
    assert_eq!(store, Store::None);
    assert!(line.contains("will not be saved"), "{line}");
}

#[test]
fn plaintext_nobody_asked_for_is_a_warning() {
    let warns = |requested, probe: fn() -> Result<(), String>| {
        worth_a_warning(requested, decide(requested, Path::new("/p/cookies"), probe).0)
    };
    assert!(warns("auto", locked), "a fallback to plaintext");
    assert!(warns("nonsense", present), "a misspelled setting");
    assert!(warns("keyring", locked), "nothing saved");
    assert!(!warns("file", locked), "chosen");
    assert!(!warns("auto", present));
}

#[test]
fn nothing_here_can_stop_a_client_starting() {
    // The rule the whole module is built to, as an assertion: every
    // combination of setting and machine resolves to a store, and no
    // combination resolves to an error a caller could propagate.
    for requested in ["", "auto", "keyring", "file", "nonsense"] {
        for probe in [present as fn() -> Result<(), String>, locked] {
            let (_store, line) = decide(requested, Path::new("/profiles/default/cookies"), probe);
            assert!(!line.is_empty(), "every outcome is announced");
        }
    }
}

#[test]
fn a_stored_body_is_not_readable_by_other_users() {
    // The profile directory is already 0700, but it can be copied, archived or synced by
    // something that does not keep that mode, and the file's own mode travels with it.
    let dir = scratch("perms");
    save(Store::File, &dir, Kind::Cookies, "a=b\n").unwrap();
    let mode = std::fs::metadata(dir.join("cookies")).unwrap().permissions().mode();
    assert_eq!(mode & 0o177, 0, "a session must not be readable by anyone else");
}

#[test]
fn an_interrupted_write_cannot_leave_half_a_session() {
    // Temp file plus rename, observed rather than assumed: after a save the
    // temp name must not exist, so nothing can later be mistaken for a
    // store.
    let dir = scratch("atomic");
    save(Store::File, &dir, Kind::Cookies, "a=1\n").unwrap();
    save(Store::File, &dir, Kind::Cookies, "a=2\n").unwrap();
    assert!(!dir.join("cookies.new").exists(), "the temp file must not survive");
    assert_eq!(load(Store::File, &dir, Kind::Cookies).as_deref(), Some("a=2\n"));
}

#[test]
fn nothing_saved_is_not_a_failure() {
    // Every absence has to read as an ordinary signed-out launch. Turning
    // "you were logged out" into "the client would not start" is strictly
    // worse, and is the rule this module is built to.
    let dir = scratch("absent");
    assert!(load(Store::File, &dir, Kind::Cookies).is_none());
    assert!(load(Store::None, &dir, Kind::Cookies).is_none());
    assert!(save(Store::None, &dir, Kind::Cookies, "a=b").is_ok());
    assert!(erase(Store::File, &dir, Kind::Identity).is_ok());
}

#[test]
fn erasing_overwrites_before_unlinking() {
    // Only the deterministic part is asserted: the file and any `.new` temp are
    // gone. Nothing here can check that the bytes were overwritten first.
    let dir = scratch("shred");
    save(Store::File, &dir, Kind::Cookies, ".ROBLOSECURITY=fake\n").unwrap();
    erase(Store::File, &dir, Kind::Cookies).unwrap();
    assert!(is_marker(&dir.join("cookies")));
    assert!(!dir.join("cookies.new").exists());
}

#[test]
fn two_profiles_cannot_read_each_others_session() {
    // The attribute set is the whole of the isolation between profiles, and
    // between an agent's scratch profile and the one somebody plays on.
    // Both are called `default`; only the path tells them apart.
    let a = attributes(Path::new("/home/someone/.local/share/cordial/profiles/default"), Kind::Cookies);
    let b = attributes(Path::new("/home/someone/.cache/scratch/cordial/profiles/default"), Kind::Cookies);
    assert_ne!(a, b, "two roots with the same profile name must not share an item");
    let cookies = attributes(Path::new("/p/default"), Kind::Cookies);
    let identity = attributes(Path::new("/p/default"), Kind::Identity);
    assert_ne!(cookies, identity, "the two stores must be separate items");
}

struct KeyringCleanup<'a> {
    dir: &'a Path,
    kind: Kind,
}

impl Drop for KeyringCleanup<'_> {
    fn drop(&mut self) {
        let _ = erase(Store::Keyring, self.dir, self.kind);
    }
}

/// The live tests take turns with the real service. All calls share one worker
/// thread and the first also pays for connecting, so run side by side a probe
/// could queue past its two-second timeout, and the other test fails as though a
/// session were lost.
fn live_service() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A timeout part-way through is the machine being slow, not a wrong
/// answer, and is reported as a skip rather than passed off as either.
fn service_timed_out() -> bool {
    let wedged = keyring::wedged();
    if wedged {
        println!("skipped: the secret service stopped answering part-way through");
    }
    wedged
}

/// The real thing, against the real service. Skipped where there is none, and
/// the skip is printed so that a test which did nothing does not look like one
/// that passed.
#[test]
fn a_session_survives_the_round_trip_through_the_service() {
    let _turn = live_service();
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    if let Err(why) = usable() {
        println!("skipped: {why}");
        return;
    }
    let _cleanup = KeyringCleanup { dir, kind: Kind::Cookies };
    // Obviously fake, and short. No test in this repository holds a real
    // token, at any verbosity.
    let body = "# cordial test\nroblox.com\tCORDIALTEST=not-a-session\n";
    let saved = save(Store::Keyring, dir, Kind::Cookies, body);
    let back = load(Store::Keyring, dir, Kind::Cookies);
    let seen = snapshot(SnapshotRequest {
        store: Store::Keyring,
        profile_dir: dir,
        kind: Kind::Cookies,
        max_bytes: 1024 * 1024,
    });
    let erased = erase(Store::Keyring, dir, Kind::Cookies);
    let gone = load(Store::Keyring, dir, Kind::Cookies);
    if service_timed_out() {
        return;
    }
    saved.unwrap();
    assert_eq!(back.as_deref(), Some(body), "what was stored must come back byte for byte");
    assert_eq!(
        seen.as_deref(),
        Some(body.as_bytes()),
        "the launcher's read-only path must decode the same service value"
    );
    erased.unwrap();
    assert!(gone.is_none(), "and a removed item must not linger in somebody's keyring");
}

#[test]
fn a_plaintext_store_is_adopted_and_destroyed() {
    // The migration end to end. The migrating launch has to get the body back
    // as well as store it, or the upgrade signs the user out.
    let _turn = live_service();
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    if let Err(why) = usable() {
        println!("skipped: {why}");
        return;
    }
    let _cleanup = KeyringCleanup { dir, kind: Kind::Cookies };
    let body = "# cordial test\nroblox.com\tCORDIALTEST=adopt-me\n";
    save(Store::File, dir, Kind::Cookies, body).unwrap();
    let migrated = load(Store::Keyring, dir, Kind::Cookies);
    let file_left = dir.join("cookies").exists();
    let next = load(Store::Keyring, dir, Kind::Cookies);
    if service_timed_out() {
        return;
    }
    assert_eq!(migrated.as_deref(), Some(body), "the migrating launch must still be signed in");
    assert!(!file_left, "and the plaintext file must be gone");
    assert_eq!(next.as_deref(), Some(body), "the next launch must read it from the service");
    erase(Store::Keyring, dir, Kind::Cookies).unwrap();
}

#[test]
fn keyring_only_without_a_keyring_is_signed_out_and_the_file_is_left_alone() {
    let config = tempfile::tempdir().unwrap();
    let profile = tempfile::tempdir().unwrap();
    let setting = config.path().join("cordial/secret-store");
    let dirs = [profile.path().to_path_buf()];
    save(Store::File, profile.path(), Kind::Cookies, "kept").unwrap();

    change_with(Choice::Keyring, Choice::Automatic, &setting, &dirs, locked).unwrap();

    assert_eq!(std::fs::read_to_string(&setting).unwrap(), "keyring");
    assert_eq!(decide("keyring", profile.path(), locked).0, Store::None);
    assert_eq!(load(Store::None, profile.path(), Kind::Cookies), None);
    assert_eq!(std::fs::read_to_string(profile.path().join("cookies")).unwrap(), "kept");
    // And back to Automatic is the absence of the file.
    change_with(Choice::Automatic, Choice::Keyring, &setting, &dirs, locked).unwrap();
    assert!(!setting.exists());
}

#[test]
fn changing_the_store_moves_every_value_and_a_failure_moves_none() {
    let _turn = live_service();
    if let Err(why) = usable() {
        println!("skipped: {why}");
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let profile = tempfile::tempdir().unwrap();
    let dir = profile.path();
    let dirs = [dir.to_path_buf()];
    let setting = config.path().join("secret-store");
    let _cookies = KeyringCleanup { dir, kind: Kind::Cookies };
    let _identity = KeyringCleanup { dir, kind: Kind::Identity };
    let cookies = "# cordial test\nroblox.com\tCORDIALTEST=move-me\n";
    let local = r#"{"1":{"TestKey":"not-a-token=a\nb"}}"#;
    save(Store::File, dir, Kind::Cookies, cookies).unwrap();
    save(Store::File, dir, Kind::Identity, "{}").unwrap();

    // Something that cannot be moved: nothing is deleted or saved.
    std::fs::write(dir.join(LOCAL_STORAGE_FILE), "not json").unwrap();
    let refused = change_with(Choice::Keyring, Choice::File, &setting, &dirs, usable);
    if service_timed_out() {
        return;
    }
    assert!(refused.is_err());
    assert!(dir.join("cookies").exists() && !setting.exists());

    std::fs::write(dir.join(LOCAL_STORAGE_FILE), local).unwrap();
    let to_keyring = change_with(Choice::Keyring, Choice::File, &setting, &dirs, usable);
    if service_timed_out() {
        return;
    }
    to_keyring.unwrap();
    for name in ["cookies", "identity", LOCAL_STORAGE_FILE] {
        assert!(!dir.join(name).exists(), "{name} left behind");
    }
    assert_eq!(load(Store::Keyring, dir, Kind::Cookies).as_deref(), Some(cookies));

    let to_file = change_with(Choice::File, Choice::Keyring, &setting, &dirs, usable);
    if service_timed_out() {
        return;
    }
    to_file.unwrap();
    assert_eq!(std::fs::read_to_string(&setting).unwrap(), "file");
    assert_eq!(std::fs::read_to_string(dir.join("cookies")).unwrap(), cookies);
    assert_eq!(std::fs::read_to_string(dir.join("identity")).unwrap(), "{}");
    assert_eq!(std::fs::read_to_string(dir.join(LOCAL_STORAGE_FILE)).unwrap(), local);
    // Asked of the service itself: `load` would adopt the file straight back.
    let left = read_keyring(&attributes(dir, Kind::Cookies));
    assert_eq!(left, Ok(None), "the old copy is deleted");
}

/// One item in a service that can be locked, standing in for the real one.
#[derive(Default)]
struct Fake {
    item: std::cell::RefCell<Option<String>>,
    locked: std::cell::Cell<bool>,
}

impl Fake {
    fn holding(body: &str) -> Fake {
        Fake { item: Some(encode_keyring(body)).into(), ..Fake::default() }
    }

    fn ask(&self, request: Ask) -> Answer {
        if self.locked.get() {
            return locked().map(|()| None);
        }
        match request {
            Ask::Read(_) => return Ok(self.item.borrow().clone()),
            Ask::Write { body, .. } => *self.item.borrow_mut() = Some(body),
            Ask::Remove(_) => *self.item.borrow_mut() = None,
            Ask::Move(_) => return Ok(None),
            Ask::Usable | Ask::List(_) => unreachable!(),
        }
        Ok(None)
    }
}

#[test]
fn a_sign_out_with_a_locked_keyring_stays_signed_out() {
    let dir = scratch("marker-file");
    let fake = Fake::holding("old login");
    let ask = |request| fake.ask(request);
    // `auto` with a locked keyring is `File`: sign in, then out.
    save_with(Store::File, &dir, Kind::Identity, "new login", &ask).unwrap();
    erase_with(Store::File, &dir, Kind::Identity, &ask).unwrap();
    assert_eq!(load_with(Store::File, &dir, Kind::Identity, &ask), None);
    // The next launch, unlocked.
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Identity, &ask), None);
    assert!(fake.item.borrow().is_none(), "the old login must be removed");
    assert!(!dir.join("identity").exists(), "and then the marker has done its job");
}

#[test]
fn a_removal_that_fails_is_tried_again_and_the_login_stays_gone() {
    let dir = scratch("marker-keyring");
    let fake = Fake::holding("old login");
    let ask = |request| fake.ask(request);
    fake.locked.set(true);
    assert!(erase_with(Store::Keyring, &dir, Kind::Cookies, &ask).is_err());
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask), None);
    assert_eq!(load_with(Store::File, &dir, Kind::Cookies, &ask), None);
    assert!(is_marker(&dir.join("cookies")), "kept until the keyring answers");
    fake.locked.set(false);
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask), None);
    assert!(fake.item.borrow().is_none());
    assert!(!dir.join("cookies").exists());
}

#[test]
fn signing_in_again_after_a_missed_sign_out_keeps_the_new_login() {
    // Into the keyring, and into a file that a later launch adopts.
    for first in [Store::Keyring, Store::File] {
        let dir = scratch("marker-again");
        let fake = Fake::holding("old login");
        let ask = |request| fake.ask(request);
        fake.locked.set(true);
        assert!(erase_with(Store::Keyring, &dir, Kind::Identity, &ask).is_err());
        fake.locked.set(false);
        save_with(first, &dir, Kind::Identity, "new login", &ask).unwrap();
        for _launch in 0..2 {
            assert_eq!(load_with(Store::Keyring, &dir, Kind::Identity, &ask).as_deref(), Some("new login"));
        }
    }
}

#[test]
fn the_file_store_never_asks_the_keyring() {
    let dir = scratch("marker-silent");
    let ask = |_: Ask| -> Answer { unreachable!("the file store must not touch the keyring") };
    // Nothing saved, so nothing is left to remove a keyring item later.
    erase_with(Store::File, &dir, Kind::Cookies, &ask).unwrap();
    assert!(!dir.join("cookies").exists());
    save_with(Store::File, &dir, Kind::Cookies, "a login", &ask).unwrap();
    erase_with(Store::File, &dir, Kind::Cookies, &ask).unwrap();
    assert_eq!(load_with(Store::File, &dir, Kind::Cookies, &ask), None);
    save_with(Store::File, &dir, Kind::Cookies, SIGNED_IN, &ask).unwrap();
    assert_eq!(load_with(Store::File, &dir, Kind::Cookies, &ask).as_deref(), Some(SIGNED_IN));
}

#[test]
fn moving_into_the_keyring_keeps_a_sign_outs_marker() {
    let dir = scratch("marker-move");
    std::fs::write(dir.join("identity"), "").unwrap();
    std::fs::write(dir.join("cookies"), "copied by now").unwrap();
    super::choice::remove_old(&dir, Store::Keyring).unwrap();
    assert!(is_marker(&dir.join("identity")));
    assert!(!dir.join("cookies").exists());
}

/// Cookie stores in the shape `cookies.rs` writes, signed in and not.
const SIGNED_IN: &str = "roblox.com\tGuestData=UserID=1; .ROBLOSECURITY=fake\n";
const SIGNED_OUT: &str = "roblox.com\tGuestData=UserID=-1; RBXEventTrackerV2=x\n";

#[test]
fn a_launch_that_never_saw_the_login_does_not_replace_it() {
    let dir = scratch("guest");
    let fake = Fake::holding(SIGNED_IN);
    let ask = |request| fake.ask(request);
    // `auto` with a locked keyring is `File`: the engine's signed-out jar is saved.
    save_with(Store::File, &dir, Kind::Cookies, SIGNED_OUT, &ask).unwrap();
    for _launch in 0..2 {
        assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(SIGNED_IN));
    }
    assert!(!dir.join("cookies").exists());
}

#[test]
fn a_sign_out_outlasts_the_signed_out_jar_saved_after_it() {
    let dir = scratch("guest-after");
    let fake = Fake::holding(SIGNED_IN);
    let ask = |request| fake.ask(request);
    save_with(Store::File, &dir, Kind::Cookies, SIGNED_IN, &ask).unwrap();
    erase_with(Store::File, &dir, Kind::Cookies, &ask).unwrap();
    // The flush that follows a sign-out.
    save_with(Store::File, &dir, Kind::Cookies, SIGNED_OUT, &ask).unwrap();
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask), None);
    assert!(fake.item.borrow().is_none(), "the login signed out of must be removed");
}

#[test]
fn moving_into_the_keyring_does_not_replace_a_login_with_a_signed_out_jar() {
    let dir = scratch("guest-move");
    let fake = Fake::holding(SIGNED_IN);
    let ask = |request| fake.ask(request);
    std::fs::write(dir.join("cookies"), SIGNED_OUT).unwrap();
    super::choice::copy_to_keyring(&dir, &ask).unwrap();
    assert_eq!(*fake.item.borrow(), Some(encode_keyring(SIGNED_IN)));
}

#[test]
fn a_snapshot_looks_past_a_signed_out_jar_as_a_load_does() {
    let dir = scratch("guest-snapshot");
    std::fs::write(dir.join("cookies"), SIGNED_OUT).unwrap();
    let request = SnapshotRequest { store: Store::Keyring, profile_dir: &dir, kind: Kind::Cookies, max_bytes: 1024 };
    let seen = snapshot_with(request, |_| Ok(Some(SIGNED_IN.to_string())));
    assert_eq!(seen.as_deref(), Some(SIGNED_IN.as_bytes()));
}

#[test]
fn a_file_a_failed_adoption_left_does_not_undo_a_later_save() {
    let dir = scratch("stale-file");
    let fake = Fake::holding("old item");
    let ask = |request| fake.ask(request);
    std::fs::write(dir.join("identity"), "from the file").unwrap();
    fake.locked.set(true);
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Identity, &ask).as_deref(), Some("from the file"));
    fake.locked.set(false);
    save_with(Store::Keyring, &dir, Kind::Identity, "newer login", &ask).unwrap();
    assert!(!dir.join("identity").exists());
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Identity, &ask).as_deref(), Some("newer login"));
}

#[test]
fn a_file_is_kept_current_while_the_keyring_will_not_hand_back_what_it_was_given() {
    let dir = scratch("stale-unread");
    std::fs::write(dir.join("identity"), "from the file").unwrap();
    // Takes a write, hands back nothing.
    save_with(Store::Keyring, &dir, Kind::Identity, "newer login", &|_| Ok(None)).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("identity")).unwrap(), "newer login");
}

#[test]
fn a_signed_out_save_leaves_the_only_file_holding_a_session() {
    let dir = scratch("stale-only-copy");
    let fake = Fake::default();
    std::fs::write(dir.join("cookies"), SIGNED_IN).unwrap();
    save_with(Store::Keyring, &dir, Kind::Cookies, SIGNED_OUT, &|request| fake.ask(request)).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("cookies")).unwrap(), SIGNED_IN);
}

/// Neither sign-out notification has been seen to fire, so the jar losing its
/// session may be all there is.
#[test]
fn a_session_leaving_the_file_is_a_sign_out_without_any_event() {
    let dir = scratch("guest-signout");
    let fake = Fake::holding(SIGNED_IN);
    let ask = |request| fake.ask(request);
    save_with(Store::File, &dir, Kind::Cookies, SIGNED_IN, &ask).unwrap();
    // Twice: the next flush must not put the signed-out jar over the marker.
    for _flush in 0..2 {
        save_with(Store::File, &dir, Kind::Cookies, SIGNED_OUT, &ask).unwrap();
    }
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask), None);
    assert!(fake.item.borrow().is_none(), "the older login must not come back");
}

#[test]
fn a_logout_with_nobody_signed_in_leaves_nothing() {
    let dir = scratch("guest-logout");
    let fake = Fake::holding(SIGNED_IN);
    let ask = |request| fake.ask(request);
    // The signed-out jar a launch with the keyring locked has already saved.
    save_with(Store::File, &dir, Kind::Cookies, SIGNED_OUT, &ask).unwrap();
    erase_with(Store::File, &dir, Kind::Cookies, &ask).unwrap();
    assert!(!dir.join("cookies").exists());
    assert_eq!(load_with(Store::Keyring, &dir, Kind::Cookies, &ask).as_deref(), Some(SIGNED_IN));
}

#[test]
fn a_repeated_store_line_is_counted_not_said_each_time() {
    let mut said = (String::new(), 0);
    let mut say = |line: &str| unless_repeated(&mut said, line.to_string());
    assert_eq!(say("a").as_deref(), Some("a"));
    assert_eq!(say("a"), None);
    assert_eq!(say("a"), None);
    assert_eq!(say("a").as_deref(), Some("a (4 times now)"));
    assert_eq!(say("b").as_deref(), Some("b"));
    assert_eq!(say("a").as_deref(), Some("a"));
}

/// The note the launcher reads: left when a signed-in jar was not kept, gone
/// after one that was, and never holding any of it.
#[test]
fn a_sign_in_that_was_not_saved_leaves_a_note_without_it() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let login = "roblox.com\t.ROBLOSECURITY=not-a-real-one";

    save(Store::None, dir, Kind::Cookies, login).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(UNSAVED)).unwrap(), "keyring");
    assert_eq!(take_unsaved(dir), Some(Unsaved::Keyring));
    assert_eq!(take_unsaved(dir), None, "said once");

    save(Store::None, dir, Kind::Cookies, "roblox.com\tGuestData=1").unwrap();
    assert_eq!(take_unsaved(dir), None, "nobody was signed in");

    save(Store::None, dir, Kind::Cookies, login).unwrap();
    save(Store::File, dir, Kind::Cookies, login).unwrap();
    assert_eq!(take_unsaved(dir), None, "a later save made it good");

    std::fs::remove_file(dir.join(Kind::Cookies.name())).unwrap();
    std::fs::create_dir(dir.join(Kind::Cookies.name())).unwrap();
    save(Store::File, dir, Kind::Cookies, login).unwrap_err();
    assert_eq!(take_unsaved(dir), None, "the login that was kept before");
    save(Store::File, dir, Kind::Cookies, "roblox.com\t.ROBLOSECURITY=another").unwrap_err();
    assert_eq!(take_unsaved(dir), Some(Unsaved::Other));
}
