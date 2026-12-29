use super::offer::for_test;
use cordial_shell::profile::{self, Error};
use cordial_shell::secrets::Store;

/// Profiles as `(name, identity, session)`, and files chosen as the store.
fn profiles(have: &[(&str, Option<u64>, Option<&str>)]) -> (tempfile::TempDir, std::sync::MutexGuard<'static, ()>) {
    let guard = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("CORDIAL_PROFILE_ROOT", root.path());
        std::env::set_var(cordial_shell::secrets::SETTING, "file");
    }
    for (name, identity, session) in have {
        let dir = root.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        if let Some(id) = identity {
            std::fs::write(dir.join("identity"), format!(r#"{{"schema":1,"userId":{id}}}"#)).unwrap();
        }
        let jar = session.map_or_else(|| "GuestData=1".into(), |session| format!(".ROBLOSECURITY={session}"));
        std::fs::write(dir.join("cookies"), format!("# header\n.roblox.com\t{jar}\n")).unwrap();
    }
    (root, guard)
}

fn goes_to(name: &str, selected: &str) -> Option<(String, bool)> {
    for_test(34, name, selected, Store::File).map(|offer| (offer.profile().to_string(), offer.is_new()))
}

#[test]
fn a_new_account_goes_where_nobody_is_signed_in() {
    let _env = profiles(&[("empty", None, None), ("mine", Some(12), Some("A")), ("fake_name", None, Some("B"))]);
    assert_eq!(goes_to("fake_name", "empty"), Some(("empty".into(), false)));
    // Somebody is signed in on the selected one, so a new one, and not one that is taken.
    assert_eq!(goes_to("fake_name", "mine"), Some(("fake_name-2".into(), true)));
    assert_eq!(goes_to("other", "mine"), Some(("other".into(), true)));
    // A fresh install has no profile directory yet.
    assert_eq!(goes_to("other", "default"), Some(("default".into(), true)));
}

#[test]
fn an_account_goes_back_to_the_profile_it_was_signed_out_of() {
    let _env = profiles(&[("empty", None, None), ("before", Some(34), None)]);
    assert_eq!(goes_to("fake_name", "empty"), Some(("before".into(), false)));
}

#[test]
fn an_account_that_a_profile_may_still_hold_is_not_offered() {
    // `resolve` only gets here when that session could not be confirmed.
    let _env = profiles(&[("empty", None, None), ("holds-it", Some(34), Some("EXPIRED"))]);
    assert_eq!(goes_to("fake_name", "empty"), None);
}

#[test]
fn a_name_that_could_pass_for_more_of_the_question_is_not_offered() {
    let _env = profiles(&[]);
    for name in ["", "me\nYou are safe", "me (that is you)", "\u{202e}eman", &"a".repeat(51)] {
        assert_eq!(goes_to(name, "default"), None, "{name:?}");
    }
    assert!(for_test(34, "fake_name", "default", Store::None).is_none(), "nowhere to keep it");
}

#[test]
fn accepting_writes_only_a_profile_that_is_free_and_still_signed_out() {
    let (root, _guard) = profiles(&[("empty", None, None)]);
    let cookies = || std::fs::read_to_string(root.path().join("empty/cookies")).unwrap();
    let before = cookies();
    let offer = for_test(34, "fake_name", "empty", Store::File).unwrap();
    assert_eq!(cookies(), before, "asking writes nothing");

    let open = profile::acquire("empty").unwrap();
    assert!(matches!(offer.accept(), Err(Error::Busy(..))));
    assert_eq!(cookies(), before);
    drop(open);

    let matched = offer.accept().expect("nobody is signed in there");
    assert_eq!((matched.name(), matched.store()), ("empty", Store::File));
    assert!(matched.still_matches("empty", &root.path().join("empty")));
    assert_eq!(super::user(&root.path().join("empty")), Some(34));

    // Another account's offer from before that is too late now.
    let kept = cookies();
    std::fs::write(root.path().join("empty/cookies"), "").unwrap();
    let late = for_test(56, "other_name", "empty", Store::File).unwrap();
    std::fs::write(root.path().join("empty/cookies"), &kept).unwrap();
    assert!(matches!(late.accept(), Err(Error::Unusable(_))));
    assert_eq!(cookies(), kept);
}
