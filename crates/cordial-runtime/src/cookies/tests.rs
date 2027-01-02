use super::*;
use std::os::unix::fs::PermissionsExt;

/// The name the file store uses, for the tests that look at the file.
const FILE: &str = KIND.name();

fn scratch(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("cordial-cookie-test-{tag}"));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

/// Pinned to the file store: a unit test must not touch a developer's real
/// keyring. That path is tested in `secrets.rs`.
fn save(dir: &Path, records: &[(String, Jar)]) -> std::io::Result<()> {
    save_to(Store::File, dir, records)
}

fn load(dir: &Path) -> Vec<(String, Jar)> {
    load_from(Store::File, dir)
}

#[test]
fn a_saved_session_is_not_readable_by_other_users() {
    // The directory is 0700 already, but a copied or synced profile may not
    // keep that; the file's mode travels with it.
    let dir = scratch("perms");
    save(&dir, &[("roblox.com".into(), Jar::from_stored("a=b".into()))]).unwrap();
    let mode = std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
    assert_eq!(mode & 0o177, 0, "a session must not be readable by anyone else");
}

#[test]
fn a_session_survives_the_round_trip() {
    // The whole bug in one assertion: what was saved is what comes back.
    let dir = scratch("roundtrip");
    let written = vec![
        ("roblox.com".to_string(), Jar::from_stored(".ROBLOSECURITY=xxx; path=/".into())),
        (".roblox.com".to_string(), Jar::from_stored("GuestData=UserID=-1".into())),
    ];
    save(&dir, &written).unwrap();
    let read = load(&dir);
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].0, "roblox.com");
    assert_eq!(read[0].1.expose(), ".ROBLOSECURITY=xxx; path=/");
    assert_eq!(read[1].1.expose(), "GuestData=UserID=-1");
}

#[test]
fn no_session_saved_reads_as_signed_out_rather_than_as_a_failure() {
    // A missing or corrupt store must present as an ordinary signed-out
    // launch. Returning an error here would turn "you were logged out" into
    // "the client would not start", which is strictly worse.
    let dir = scratch("absent");
    assert!(load(&dir).is_empty());
    std::fs::write(dir.join(FILE), "not a store at all\n\n#\n").unwrap();
    assert!(load(&dir).is_empty());
}

#[test]
fn an_interrupted_write_cannot_leave_a_half_token() {
    // The temp file plus rename, observed rather than assumed: after a
    // save, the temp name must not exist, so nothing can later be mistaken
    // for a store. A reader sees the whole old file or the whole new one.
    let dir = scratch("atomic");
    save(&dir, &[("roblox.com".into(), Jar::from_stored("a=1".into()))]).unwrap();
    save(&dir, &[("roblox.com".into(), Jar::from_stored("a=2".into()))]).unwrap();
    assert!(!dir.join(format!("{FILE}.new")).exists(), "the temp file must not survive");
    assert_eq!(load(&dir)[0].1.expose(), "a=2", "the second save must win whole");
}

#[test]
fn one_record_per_line_whatever_the_jar_contains() {
    // Whatever a value contains, the writer must not turn one record into two.
    let dir = scratch("layout");
    let jar = ".ROBLOSECURITY=a-value-with-a-\\-backslash; other=1";
    save(&dir, &[("roblox.com".into(), Jar::from_stored(jar.into()))]).unwrap();

    let raw = std::fs::read_to_string(dir.join(FILE)).unwrap();
    assert_eq!(raw.lines().count(), 2, "header plus exactly one record: {raw:?}");

    let read = load(&dir);
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].1.expose(), jar, "and it must come back byte for byte");
}

#[test]
fn escaping_round_trips_every_separator_it_has_to() {
    // Including a literal backslash, which is what makes the escape
    // reversible rather than merely usually reversible.
    for original in ["a\tb", "a\nb", "a\\b", "a\\tb", "trailing\\", ".roblox.com\tTRUE\t/\tTRUE\t0\tname\tvalue"] {
        assert_eq!(unescape(&escape(original)), original, "on {original:?}");
    }
}

#[test]
fn a_store_in_the_pre_conversion_format_is_discarded_not_replayed() {
    // A Netscape-form store restores nothing while reporting success, so it
    // is treated as absent.
    let dir = scratch("stale-format");
    let netscape = "#HttpOnly_.roblox.com\tTRUE\t/\tFALSE\t0\t.ROBLOSECURITY\tvalue";
    save(
        &dir,
        &[
            ("roblox.com".into(), Jar::from_stored(netscape.into())),
            ("apis.roblox.com".into(), Jar::from_stored("a=1; b=2".into())),
        ],
    )
    .unwrap();
    let read = load(&dir);
    assert_eq!(read.len(), 1, "the Netscape-form record must not be replayed");
    assert_eq!(read[0].0, "apis.roblox.com", "and the settable one must survive");
}

#[test]
fn a_host_that_would_split_a_record_is_refused() {
    // The jar is escaped because it really does contain tabs; the host is
    // not, because a host holding a separator is not something the engine
    // produces and a mangled key is a record nobody finds again.
    let dir = scratch("bad-host");
    save(
        &dir,
        &[
            ("roblox.com".into(), Jar::from_stored("good=1".into())),
            ("evil\tcom".into(), Jar::from_stored("a=1".into())),
        ],
    )
    .unwrap();
    let read = load(&dir);
    assert_eq!(read.len(), 1, "only the well-formed record survives");
    assert_eq!(read[0].0, "roblox.com");
}

#[test]
fn a_web_window_gets_the_engines_jar_although_nothing_was_saved() {
    let jar = |v: &str| vec![("roblox.com".to_string(), Jar::from_stored(v.into()))];
    let live = live_or_stored(jar("GuestData=new"), || panic!("the store must not be read"));
    assert_eq!(live[0].1.expose(), "GuestData=new");
    // Before the app bridge is up the engine answers nothing.
    let stored = live_or_stored(Vec::new(), || jar("GuestData=saved"));
    assert_eq!(stored[0].1.expose(), "GuestData=saved");
}

/// [`ERASURES`] is the process's, so tests that sign out or care take turns.
static TURN: Mutex<()> = Mutex::new(());

fn pulled(dir: &Path, jar: &str) -> Pulled {
    Pulled {
        store: Store::File,
        dir: dir.to_path_buf(),
        records: vec![("roblox.com".into(), Jar::from_stored(jar.into()))],
        reason: "test".into(),
        erasures: ERASURES.load(Ordering::Acquire),
    }
}

fn saved(dir: &Path) -> Option<String> {
    load(dir).first().map(|(_, jar)| jar.expose().to_string())
}

#[test]
fn a_slow_write_does_not_hold_the_caller_and_the_newest_jar_is_kept() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("slow");
    // A write that is stuck on the disk or the keyring.
    let stuck = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let (done, returned) = std::sync::mpsc::channel();
    let theirs = dir.clone();
    std::thread::spawn(move || {
        write_in_background(pulled(&theirs, "a=old"));
        write_in_background(pulled(&theirs, "a=new"));
        done.send(()).unwrap();
    });
    let returned = returned.recv_timeout(std::time::Duration::from_secs(5));
    assert_eq!(saved(&dir), None);
    drop(stuck);
    returned.expect("the input thread waited for the write");
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while saved(&dir).is_none() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(saved(&dir).as_deref(), Some("a=new"));
}

#[test]
fn a_jar_pulled_before_a_sign_out_is_not_written_after_it() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("late");
    let before = pulled(&dir, ".ROBLOSECURITY=old");
    erase_from(Store::File, &dir, true).unwrap();
    *PENDING.lock().unwrap() = Some(before);
    write_pending();
    assert_eq!(saved(&dir), None, "that would sign the user back in");
}

#[test]
fn signing_out_before_the_first_flush_still_leaves_the_marker() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("early-signout");
    erase_from(Store::File, &dir, true).unwrap();
    assert_eq!(std::fs::read(dir.join(FILE)).ok(), Some(Vec::new()));
    // Nobody signed in: nothing to sign the keyring out of later.
    let dir = scratch("no-signout");
    erase_from(Store::File, &dir, false).unwrap();
    assert!(!dir.join(FILE).exists());
}

#[test]
fn the_periodic_save_leaves_an_unchanged_jar_alone() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("unchanged");
    let write = |jar: &str, reason: &str| {
        *PENDING.lock().unwrap() = Some(Pulled { reason: reason.into(), ..pulled(&dir, jar) });
        write_pending();
    };
    write("a=1", "periodic");
    assert_eq!(saved(&dir).as_deref(), Some("a=1"));
    // Removed behind its back, so a write can be told from none.
    std::fs::remove_file(dir.join(FILE)).unwrap();
    write("a=1", "periodic");
    assert_eq!(saved(&dir), None, "rewritten although nothing changed");
    write("a=1", "teardown");
    assert_eq!(saved(&dir).as_deref(), Some("a=1"));
    write("a=2", "periodic");
    assert_eq!(saved(&dir).as_deref(), Some("a=2"));
}

#[test]
fn a_jar_does_not_print_its_contents() {
    // The guard that matters most, because the leak this prevents is a
    // one-line diagnostic somebody adds while debugging something else.
    let jar = Jar::from_stored(".ROBLOSECURITY=super-secret-value".into());
    let shown = format!("{jar:?}");
    assert!(!shown.contains("secret"), "Debug must not reveal a session");
    assert!(shown.contains("33 bytes"), "but it must still be useful: {shown}");
}

/// One record as `nativeGetCookiesForDomain` hands it out, in the shape
/// measured above [`to_settable`].
fn record(name: &str, value: &str) -> String {
    format!("#HttpOnly_.roblox.com\tTRUE\t/\tFALSE\t0\t{name}\t{value}")
}

#[test]
fn what_the_engine_hands_out_becomes_what_it_takes_back() {
    // Get this wrong and the engine accepts the jar, keeps nothing, and
    // the next launch is signed out with no error anywhere.
    let jar = [
        record(".ROBLOSECURITY", "_|WARNING:-DO-NOT-SHARE-THIS.|_ABC=="),
        record("GuestData", "UserID=-1"),
        record("RBXEmpty", ""),
    ]
    .join("; ");
    assert_eq!(
        to_settable(&Jar::from_stored(jar)),
        ".ROBLOSECURITY=_|WARNING:-DO-NOT-SHARE-THIS.|_ABC==; GuestData=UserID=-1; RBXEmpty="
    );
}

#[test]
fn a_record_that_is_not_netscape_shaped_is_skipped_and_the_rest_kept() {
    let jar = ["a=b".to_string(), "too\tfew\tfields".into(), record("", "nameless"), record("kept", "yes")].join("; ");
    assert_eq!(to_settable(&Jar::from_stored(jar)), "kept=yes");
    assert_eq!(to_settable(&Jar::from_stored(String::new())), "");
}
