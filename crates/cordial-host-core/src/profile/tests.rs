use super::*;

/// `CORDIAL_PROFILE_ROOT` is process-wide and tests share a process, so each
/// holds [`crate::spawning`], which also keeps another test's child from
/// holding a claim these tests expect to be free.
fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
    let guard = crate::spawning();
    let p = crate::scratch(tag);
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_PROFILE_ROOT", &p) };
    // Beside it, since everything inside is a profile. Deleting one deletes
    // from the cache too, and that must not be the user's own.
    let cache = p.with_extension("cache");
    let _ = std::fs::remove_dir_all(&cache);
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
    (p, guard)
}

/// A profile nobody has ever held. Taking and dropping a claim made one too,
/// but a child another test was spawning could still hold a copy of that
/// lock until its `exec`, and the deletion then found the profile busy.
fn create(name: &str) {
    std::fs::create_dir_all(dir(name).unwrap()).unwrap();
}

fn file_store() -> (crate::secrets::Store, Option<String>) {
    (crate::secrets::Store::File, None)
}

/// The file store's deletion, which must not ask the keyring anything.
fn silent(_: crate::secrets::Ask) -> crate::secrets::Answer {
    unreachable!("the file store must not touch the keyring")
}

#[test]
fn deleting_a_profile_removes_its_directory_and_its_saved_sign_in() {
    let (root, _g) = scratch("remove");
    create("gone");
    create("kept");
    let dir = dir("gone").unwrap();
    std::fs::write(dir.join("cookies"), "session").unwrap();
    std::fs::write(dir.join("identity"), "who").unwrap();
    std::fs::create_dir_all(dir.join("data/files")).unwrap();
    std::fs::write(dir.join("data/files/x"), "y").unwrap();
    let characters = ["gone", "kept"].map(|name| character_dir(&root.join(name)));
    for character in &characters {
        std::fs::create_dir_all(character).unwrap();
        std::fs::write(character.join("avatar"), "who").unwrap();
    }

    assert_eq!(remove_with("gone", file_store, &silent).unwrap(), Removed::default());

    assert!(!dir.exists(), "the directory must be gone");
    assert_eq!(characters.map(|c| c.exists()), [false, true], "and its character in the cache");
    assert_eq!(list(), vec!["kept".to_string()], "only the named profile goes");
    assert!(!root.join(".gone.removing").exists(), "no half-deleted directory is left behind");
}

#[test]
fn a_profile_that_is_open_is_refused_and_untouched() {
    let (_root, _g) = scratch("remove-busy");
    let running = acquire("live").unwrap();
    std::fs::write(dir("live").unwrap().join("cookies"), "session").unwrap();
    assert!(matches!(remove_with("live", file_store, &silent), Err(RemoveError::Claim(Error::Busy(..)))));
    assert!(dir("live").unwrap().join("cookies").is_file(), "a refused deletion must delete nothing");
    drop(running);
}

#[test]
fn a_profile_that_does_not_exist_is_missing_and_is_not_created() {
    let (_root, _g) = scratch("remove-missing");
    assert!(matches!(remove_with("nothing", file_store, &silent), Err(RemoveError::Missing)));
    assert!(list().is_empty(), "asking to delete must not create it");
}

/// A previous deletion that died between the rename and the removal.
#[test]
fn an_interrupted_deletion_does_not_block_the_next() {
    let (root, _g) = scratch("remove-leftover");
    create("again");
    std::fs::create_dir_all(root.join(".again.removing/data")).unwrap();
    remove_with("again", file_store, &silent).unwrap();
    assert!(!root.join(".again.removing").exists());
    assert!(!list().contains(&"again".to_string()));
}

/// The item is keyed by the path, so a new profile of the same name is
/// asking the keyring for the deleted one's.
#[test]
fn a_profile_deleted_with_the_keyring_locked_does_not_hand_its_login_on() {
    use crate::secrets::{Ask, Store};
    let (_root, _g) = scratch("remove-locked");
    create("again");
    let locked = || (Store::File, Some("locked".to_string()));
    assert!(remove_with("again", locked, &silent).unwrap().keyring_unreached.is_some());
    create("again");
    let dir = dir("again").unwrap();

    // The next launch, unlocked, with the old items still there.
    let removed = std::cell::Cell::new(0);
    let keyring = |request| match request {
        Ask::Read(_) => Ok(Some("the old login".to_string())),
        Ask::Remove(_) => {
            removed.set(removed.get() + 1);
            Ok(None)
        }
        _ => Ok(None),
    };
    for kind in crate::secrets::KINDS {
        assert_eq!(crate::secrets::load_with(Store::Keyring, &dir, kind, &keyring), None);
    }
    assert_eq!(removed.get(), 3, "and the items go");
    assert!(crate::secrets::KINDS.iter().all(|kind| !dir.join(kind.name()).exists()));
}

#[test]
fn a_keyring_that_stops_answering_does_not_stop_the_deletion() {
    use crate::secrets::{Ask, Kind, Store};
    let (_root, _g) = scratch("remove-wedged");
    create("gone");
    let dir = dir("gone").unwrap();
    let answering = || (Store::Keyring, None);
    let removed = remove_with("gone", answering, &|_| Err("it did not answer".to_string())).unwrap();
    assert_eq!(removed.keyring_unreached.as_deref(), Some("it did not answer"));
    assert!(!dir.exists());

    // And the sign-out is owed to the next profile of that name.
    create("gone");
    let old = |request| match request {
        Ask::Read(_) => Ok(Some("the old login".to_string())),
        _ => Ok(None),
    };
    assert_eq!(crate::secrets::load_with(Store::Keyring, &dir, Kind::Identity, &old), None);
}

#[test]
fn a_file_that_cannot_be_destroyed_still_stops_the_deletion() {
    let (_root, _g) = scratch("remove-stuck");
    create("stuck");
    // A directory where the file goes, which cannot be overwritten.
    let dir = dir("stuck").unwrap();
    std::fs::create_dir(dir.join("cookies")).unwrap();
    let answering = || (crate::secrets::Store::Keyring, None);
    let removed = remove_with("stuck", answering, &|_| Ok(None));
    assert!(matches!(removed, Err(RemoveError::Erase(_))));
    assert!(dir.exists());
}

#[test]
fn deleting_a_profile_takes_its_engine_values_and_no_other_profiles() {
    use crate::secrets::{Ask, Store, LOCAL_STORAGE_SCHEMA};
    let (_root, _g) = scratch("remove-values");
    // One path begins with the whole of the other.
    create("p");
    create("p2");
    let value = |name: &str| {
        std::collections::HashMap::from([
            ("xdg:schema".to_string(), LOCAL_STORAGE_SCHEMA.to_string()),
            ("application".to_string(), "cordial".to_string()),
            ("profile".to_string(), dir(name).unwrap().display().to_string()),
            ("user".to_string(), "1".to_string()),
            ("key".to_string(), "K".to_string()),
        ])
    };
    let items = std::cell::RefCell::new(vec![value("p"), value("p2")]);
    // A search matches items that have every attribute asked for, exactly.
    let keyring = |request| {
        if let Ask::Remove(wanted) = request {
            items.borrow_mut().retain(|item| !wanted.iter().all(|(k, v)| item.get(k) == Some(v)));
        }
        Ok(None)
    };
    let removed = remove_with("p", || (Store::Keyring, None), &keyring).unwrap();
    assert_eq!(removed, Removed::default());
    assert_eq!(*items.borrow(), [value("p2")]);
}

/// **Needs a session bus and a Secret Service**, and writes one entry
/// keyed by a scratch path into it, which the deletion removes again. Run
/// with `--ignored` on a desktop session; it is the branch the file tests
/// cannot reach.
#[test]
#[ignore = "uses the desktop's Secret Service"]
fn deleting_a_profile_erases_its_keyring_session() {
    use crate::secrets::{Kind, Store};
    if crate::secrets::usable().is_err() {
        eprintln!("no usable Secret Service here; nothing was tested");
        return;
    }
    let (_root, _g) = scratch("remove-keyring");
    create("signed-in");
    let dir = dir("signed-in").unwrap();
    crate::secrets::save(Store::Keyring, &dir, Kind::Cookies, "a session token").unwrap();
    assert_eq!(crate::secrets::load(Store::Keyring, &dir, Kind::Cookies).as_deref(), Some("a session token"));

    remove("signed-in").unwrap();

    // The directory is gone, so read the same key back through the service.
    assert_eq!(
        crate::secrets::load(Store::Keyring, &dir, Kind::Cookies),
        None,
        "the token must not outlive the profile"
    );
}

#[test]
fn a_name_cannot_escape_the_profile_root() {
    assert!(!is_valid_name("../../etc"));
    assert!(!is_valid_name("/absolute"));
    assert!(!is_valid_name("has/slash"));
    assert!(!is_valid_name(""));
    assert!(is_valid_name("default"));
    assert!(is_valid_name("alt_account-2"));
}

#[test]
fn a_second_instance_cannot_take_a_held_profile() {
    let (_root, _g) = scratch("held");
    let first = acquire("default").expect("first instance takes the profile");
    let second = acquire("default");
    assert!(matches!(second, Err(Error::Busy(..))), "a second instance must be refused");
    assert!(second.unwrap_err().to_string().contains("already open"));
    drop(first);
}

#[test]
fn a_profile_is_not_readable_by_other_users() {
    let (_root, _g) = scratch("perms");
    let claim = acquire("default").unwrap();
    let mode = std::fs::metadata(claim.profile_dir()).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "profile must not be group- or world-accessible");
}

#[test]
fn a_spawned_instance_holds_the_claim_after_the_launcher_lets_go() {
    // The launcher often exits while its client runs, and the lock must not
    // go with it. `sleep` stands in for cordial-run, since the descriptor is
    // what is under test.
    let (_root, _g) = scratch("handoff");
    let claim = acquire("default").unwrap();

    let mut command = std::process::Command::new("sleep");
    command.arg("30");
    claim.hand_to(&mut command);
    let mut child = command.spawn().expect("sleep is on PATH");

    // The launcher letting go is the whole scenario; without this the test
    // would pass on the parent's own lock and prove nothing.
    drop(claim);

    let refused = acquire("default");
    assert!(refused.is_err(), "the spawned instance must still hold the profile");

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_refusal_names_the_process_actually_holding_the_profile() {
    // The PID is the recovery path for somebody with no window to close, so
    // it must be the process holding the descriptor, not the one that took
    // the lock (here, the launcher).
    let (_root, _g) = scratch("holder");
    let claim = acquire("default").unwrap();

    let mut command = std::process::Command::new("sleep");
    command.arg("30");
    claim.hand_to(&mut command);
    let mut child = command.spawn().expect("sleep is on PATH");
    drop(claim);

    let Err(Error::Busy(_, holder)) = acquire("default") else {
        panic!("a held profile must be refused");
    };
    let holder = holder.expect("a holder in this process's own namespace is identifiable");
    assert_eq!(holder.pid, child.id(), "the refusal must name the descriptor's owner");
    assert!(holder.command.contains("sleep"), "{}", holder.command);

    // `sleep` is not a client, so Cordial must neither offer to close it nor
    // do so if asked.
    assert!(!holder.is_cordial());
    assert!(holder.ask_to_stop().is_err(), "Cordial must refuse to signal a process it did not start");

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn the_claim_is_released_when_that_instance_exits() {
    // The kernel releases the lock on exit, but only if nothing else holds
    // the descriptor.
    let (_root, _g) = scratch("released");
    let claim = acquire("default").unwrap();
    let mut command = std::process::Command::new("sleep");
    command.arg("30");
    claim.hand_to(&mut command);
    let mut child = command.spawn().unwrap();
    drop(claim);

    let _ = child.kill();
    let _ = child.wait();

    assert!(acquire("default").is_ok(), "the profile must be reusable once the instance is gone");
}

/// A stand-in for `cordial-run`: a second process that claims a profile
/// through [`claim_for_instance`]. It has to be a real process, because a
/// descriptor crossing an `exec` cannot be modelled in-process, so the test
/// binary re-executes itself and selects this one. Ignored so `cargo test`
/// skips it, and it returns at once without the environment that drives it.
#[test]
#[ignore = "spawned as a child by the claim tests; it is not a test on its own"]
fn instance_helper() {
    let Ok(name) = std::env::var("CORDIAL_TEST_CLAIM") else { return };
    let report = PathBuf::from(std::env::var("CORDIAL_TEST_REPORT").unwrap());
    match claim_for_instance(&name) {
        Ok(claim) => {
            // Before the report, so the parent cannot look for the
            // grandchild's inherited descriptor before it exists.
            let grandchild = std::env::var_os("CORDIAL_TEST_GRANDCHILD")
                .map(|_| std::process::Command::new("sleep").arg("10").spawn().unwrap());
            std::fs::write(&report, format!("claimed {}", claim.profile_dir().display())).unwrap();
            if grandchild.is_some() {
                // Exit while it lives: whether the lock goes with this
                // process is the question.
                return;
            }
            // Long enough for the parent to make its assertions and kill
            // this, short enough that a parent which panicked first does
            // not leave a process behind for the rest of the day.
            std::thread::sleep(std::time::Duration::from_secs(20));
            drop(claim);
        }
        Err(e) => {
            let advice = e.advice().unwrap_or_default();
            std::fs::write(&report, format!("refused {e}\n{advice}")).unwrap();
        }
    }
}

/// Start [`instance_helper`] in a process of its own, optionally handing it
/// `claim` the way `launch.rs` hands one to `cordial-run`.
fn spawn_instance(
    tag: &str,
    name: &str,
    handed: Option<&Claim>,
    grandchild: bool,
) -> (std::process::Child, PathBuf) {
    let report = std::env::temp_dir().join(format!("cordial-shell-claim-report-{tag}"));
    let _ = std::fs::remove_file(&report);

    let mut command =
        std::process::Command::new(std::env::current_exe().expect("a test binary knows its own path"));
    command
        .args(["--exact", "profile::tests::instance_helper", "--ignored", "--test-threads=1"])
        .env("CORDIAL_TEST_CLAIM", name)
        .env("CORDIAL_TEST_REPORT", &report)
        // `CORDIAL_PROFILE_ROOT` is inherited, which is what points the
        // child at this test's scratch directory rather than at a real one.
        .stdout(std::process::Stdio::null());
    if grandchild {
        command.env("CORDIAL_TEST_GRANDCHILD", "1");
    }
    match handed {
        Some(claim) => claim.hand_to(&mut command),
        // A hand-run client, so the marker must be absent however this test
        // process was started.
        None => {
            command.env_remove(HANDED_LOCK);
        }
    }
    let child = command.spawn().expect("the test binary re-executes");
    (child, report)
}

/// What the helper wrote, once it has written it.
fn report(path: &Path) -> String {
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.is_empty()
        {
            return text;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("the spawned instance never reported (looked for {})", path.display());
}

#[test]
fn a_client_handed_a_lock_adopts_it_rather_than_refusing_itself() {
    // A client that called `acquire` unconditionally would be refused by the
    // lock it inherited, on every shell launch.
    let (_root, _g) = scratch("adopt");
    let claim = acquire("default").unwrap();
    let (mut child, report_path) = spawn_instance("adopt", "default", Some(&claim), false);
    drop(claim);

    let text = report(&report_path);
    assert!(text.starts_with("claimed"), "the handed-down lock must be adopted: {text}");

    // And it is really held, by the child, after the launcher let go.
    let Err(Error::Busy(_, holder)) = acquire("default") else {
        panic!("the instance must still hold the profile");
    };
    assert_eq!(
        holder.expect("a holder in our own namespace is identifiable").pid,
        child.id(),
        "the adopted claim must belong to the instance, not to the launcher"
    );

    let _ = child.kill();
    let _ = child.wait();
}

/// Between the launcher and the game, the game must hold the profile and a
/// plugin started beside it must not.
#[test]
fn a_handed_lock_goes_to_the_game_and_to_nothing_else_started() {
    let (_root, _g) = scratch("between");
    let claim = acquire("default").unwrap();
    // As it arrives after `hand_to` and an `exec`.
    // SAFETY: `F_SETFD` on a descriptor this test holds open.
    unsafe { fcntl(claim.file.as_raw_fd(), F_SETFD, 0 as c_int) };
    let handed = Handed::keep();

    let sleep = || {
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        command
    };
    let mut plugin = sleep().spawn().unwrap();
    let mut command = sleep();
    handed.pass_to(&mut command);
    let mut game = command.spawn().unwrap();
    drop(claim);

    let while_playing = acquire("default");
    let _ = game.kill();
    let _ = game.wait();
    let afterwards = acquire("default");
    let _ = plugin.kill();
    let _ = plugin.wait();
    assert!(matches!(while_playing, Err(Error::Busy(..))), "the game must hold the profile");
    assert!(afterwards.is_ok(), "the plugin, still running, kept the profile: {afterwards:?}");
}

#[test]
fn a_client_nobody_handed_a_lock_takes_one() {
    // The bug this change fixes: `cordial-run --profile X` is a documented
    // invocation and it took no lock at all, so four engines ran against
    // one profile on 2026-08-22 and not one was refused.
    let (_root, _g) = scratch("selfclaim");
    let (mut child, report_path) = spawn_instance("selfclaim", "default", None, false);
    assert!(report(&report_path).starts_with("claimed"));

    let Err(Error::Busy(_, holder)) = acquire("default") else {
        panic!("a hand-run client must hold its own profile");
    };
    assert_eq!(holder.expect("identifiable").pid, child.id());

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_second_hand_run_client_is_refused_and_told_what_to_do() {
    // Loud, specific, and not a crash. Everyone who has been running two
    // clients against `default` starts being refused here, so the refusal
    // has to carry its own explanation — see `Error::advice`.
    let (_root, _g) = scratch("refused");
    let held = acquire("default").expect("the first claim is free");
    let (mut child, report_path) = spawn_instance("refused", "default", None, false);

    let text = report(&report_path);
    assert!(text.starts_with("refused"), "{text}");
    assert!(text.contains("already open"), "{text}");
    assert!(text.contains(&format!("process {}", std::process::id())), "{text}");
    for var in ["XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME"] {
        assert!(text.contains(var), "{text}");
    }
    assert!(text.contains("--profile"), "{text}");

    let _ = child.wait();
    drop(held);
}

#[test]
fn a_clients_claim_dies_with_it_however_it_dies() {
    // Killed, not asked to stop: a lock that survives its holder is worse
    // than no lock, because the recovery is to find and delete a file.
    let (_root, _g) = scratch("clientexit");
    let (mut child, report_path) = spawn_instance("clientexit", "default", None, false);
    assert!(report(&report_path).starts_with("claimed"));
    let _ = child.kill();
    let _ = child.wait();

    acquire("default").expect("the profile must be free once the instance is gone");
}

#[test]
fn a_plugin_sandbox_does_not_inherit_the_profile_lock() {
    // Unless the client puts FD_CLOEXEC back, a plugin sandbox outliving it
    // keeps the profile locked.
    //
    // Handed a lock rather than taking one: a lock the client opened itself
    // is `FD_CLOEXEC` from birth, so that would test nothing.
    let (_root, _g) = scratch("cloexec");
    let claim = acquire("default").unwrap();
    let (mut child, report_path) = spawn_instance("cloexec", "default", Some(&claim), true);
    drop(claim);
    assert!(report(&report_path).starts_with("claimed"));
    let _ = child.wait(); // It exits immediately, leaving its `sleep` up.

    // The grandchild is still running; the claim must not be.
    acquire("default").expect("a sandbox must not keep the profile after the client exits");
}

#[test]
fn a_stale_marker_is_not_believed() {
    // A `CORDIAL_PROFILE_LOCK_FD` left in the environment must not make a
    // client announce a lock it does not hold.
    let (_root, _g) = scratch("stale");
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var(HANDED_LOCK, "1") }; // stdout: open, and not the lock.
    let claim = claim_for_instance("default").expect("a free profile is still claimable");
    assert_eq!(claim.profile_dir(), dir("default").unwrap());
    assert!(
        std::env::var_os(HANDED_LOCK).is_none(),
        "the marker must be consumed, or a plugin sandbox inherits a meaningless one"
    );
    // And it is a real lock, not a wrapper around fd 1.
    assert!(matches!(acquire("default"), Err(Error::Busy(..))));
    drop(claim);
}

#[test]
fn a_stale_lock_file_with_no_holder_is_not_held() {
    // Every profile keeps its `.lock` after its holder exits, so a bare file
    // must read as "not held".
    let (_root, _g) = scratch("stale-is-held");
    let dir = dir("default").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".lock"), b"").unwrap();
    assert!(!is_held("default"), "a lock file with nothing holding it must not read as running");
}

#[test]
fn a_profile_never_launched_is_not_held() {
    let (_root, _g) = scratch("never-launched-is-held");
    assert!(!is_held("nobody-has-run-this"));
}

#[test]
fn a_live_holder_is_detected_without_disturbing_it() {
    // The probe must see a real holder without taking its lock away.
    let (_root, _g) = scratch("live-is-held");
    let claim = acquire("default").unwrap();
    let mut command = std::process::Command::new("sleep");
    command.arg("10");
    claim.hand_to(&mut command);
    let mut child = command.spawn().expect("sleep is on PATH");
    drop(claim);

    assert!(is_held("default"), "a live holder must be detected");
    // Not disturbed: the child still holds the profile, so an ordinary
    // acquire is still refused after the probe.
    assert!(matches!(acquire("default"), Err(Error::Busy(..))));

    let _ = child.kill();
    let _ = child.wait();

    // And once the holder is actually gone, the same probe reports free —
    // proving this reads the kernel's live state rather than a cached
    // guess made the first time it was asked.
    let mut freed = false;
    for _ in 0..50 {
        if !is_held("default") {
            freed = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(freed, "the lock must read as free once its holder has exited");
}

#[test]
fn other_profile_is_running_ignores_the_profile_being_launched() {
    // The profile being launched is `acquire`'s to refuse and must not trip
    // the multi-instance warning; a different live one must.
    let (_root, _g) = scratch("other-running");
    let claim = acquire("default").unwrap();
    let mut command = std::process::Command::new("sleep");
    command.arg("10");
    claim.hand_to(&mut command);
    let mut child = command.spawn().expect("sleep is on PATH");
    drop(claim);

    assert!(!other_profile_is_running("default"), "a profile must not be 'other' to itself");
    assert!(other_profile_is_running("alt"), "a different, live profile must be seen");

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn different_profiles_do_not_contend() {
    // Two windows on two profiles is the supported shape and must not block.
    let (_root, _g) = scratch("distinct");
    let a = acquire("main").unwrap();
    let b = acquire("alt").unwrap();
    assert_ne!(a.profile_dir(), b.profile_dir());
}

#[test]
fn force_stop_refuses_a_process_it_did_not_start() {
    // Same guard as `ask_to_stop`, and worth its own test here rather than
    // trusting that the check was only copied correctly: `force_stop` is
    // the sharper signal, so a slip in this one does more damage.
    let holder =
        Holder { pid: 649889, command: "/usr/bin/grep -r something".into(), running_for: None, prefix: None };
    let err = holder.force_stop().expect_err("a stranger's process must be refused");
    assert!(err.contains("not a Cordial client"), "{err}");
}

#[test]
fn forcing_a_wrapper_closed_ends_the_game_behind_it_and_not_the_browser() {
    let (root, _g) = scratch("wrapped");
    let dir = root.join("default");
    // Anything with a file called `rosemary` mapped counts as Rosemary.
    let rosemary = root.join("rosemary");
    std::fs::copy("/usr/bin/sleep", &rosemary).unwrap();
    let start = |program: &Path| {
        let mut command = std::process::Command::new(program);
        command.arg("30").env("ROSEMARY_PREFIX", dir.join("rosemary").join("prefix"));
        command.spawn().unwrap()
    };
    let (mut game, mut browser) = (start(&rosemary), start(Path::new("sleep")));
    let mut wrapper = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    let command = format!("cordial-session --profile-dir {} --runtime-id x", dir.display());
    let holder = Holder { pid: wrapper.id(), command, running_for: None, prefix: None };

    holder.force_stop().unwrap();
    let _ = wrapper.wait();
    let started = std::time::Instant::now();
    while game.try_wait().unwrap().is_none() && started.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let game_ended = game.try_wait().unwrap().is_some();
    let browser_running = browser.try_wait().unwrap().is_none();
    for child in [&mut game, &mut browser] {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(game_ended, "the game outlived the force close");
    assert!(browser_running, "the browser was killed with the game");
}

#[test]
fn cpu_ticks_reads_a_real_processs_scheduled_time() {
    let _spawning = crate::spawning();
    // `sleep` barely runs, but it does get scheduled at least once to be
    // exec'd at all, so this only has to show the parse succeeds against a
    // real `/proc/<pid>/stat` line rather than assert a particular value.
    let mut child = std::process::Command::new("sleep").arg("2").spawn().expect("sleep is on PATH");
    let holder = Holder { pid: child.id(), command: "sleep".into(), running_for: None, prefix: None };
    assert!(holder.cpu_ticks().is_some(), "a running process must have readable /proc/<pid>/stat");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn cpu_ticks_is_none_for_a_pid_that_does_not_exist() {
    // `window.rs` compares two samples, so a process that is gone must be
    // `None`, not one that used no CPU.
    let holder = Holder { pid: 0, command: String::new(), running_for: None, prefix: None };
    // pid 0 is never a real process from userspace's point of view, and
    // /proc/0 does not exist.
    assert!(holder.cpu_ticks().is_none());
}

#[test]
fn wchan_names_where_a_sleeping_process_is_blocked() {
    let _spawning = crate::spawning();
    // Some kernels refuse this. When it does answer, `0` and empty must read
    // as `None`, or a caller reports "blocked in 0".
    let mut child = std::process::Command::new("sleep").arg("2").spawn().expect("sleep is on PATH");
    std::thread::sleep(std::time::Duration::from_millis(200));
    let holder = Holder { pid: child.id(), command: "sleep".into(), running_for: None, prefix: None };
    if let Some(w) = holder.wchan() {
        assert!(!w.is_empty() && w != "0", "{w}");
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn settings_with(profile: &Path, vr_used: &str) {
    let app = profile.join("data/files/appData");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("GlobalBasicSettings_13.xml"),
        format!("<roblox><Item class=\"UserGameSettings\"><Properties><bool name=\"HasEverUsedVR\">{vr_used}</bool></Properties></Item></roblox>"),
    )
    .unwrap();
    std::fs::create_dir_all(profile.join("run/exe")).unwrap();
}

#[test]
fn the_phone_build_keeps_the_top_level_and_the_quest_build_its_own() {
    let p = Path::new("/x/profiles/main");
    assert_eq!(engine_root(p, Build::Phone), p);
    assert_eq!(engine_root(p, Build::Quest), p.join("quest"));
    // The login is keyed by the profile directory, which neither build
    // changes, so both find the same saved session.
    assert_eq!(engine_data_dir(&engine_root(p, Build::Phone)), p.join("data"));
}

#[test]
fn a_phone_profile_is_never_moved() {
    let (root, _g) = scratch("quest-migrate-phone");
    let profile = root.join("phone");
    settings_with(&profile, "false");
    assert!(!migrate_quest_storage(&profile).unwrap());
    assert!(profile.join("data/files/appData/GlobalBasicSettings_13.xml").is_file());
    assert!(profile.join("run/exe").is_dir());
    assert!(!profile.join(QUEST_STORAGE).exists(), "a phone profile gained a quest/ directory");

    // Nor one with no settings at all: no evidence, no move.
    let bare = root.join("bare");
    std::fs::create_dir_all(bare.join("data/files")).unwrap();
    assert!(!migrate_quest_storage(&bare).unwrap());
    assert!(bare.join("data/files").is_dir());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn quest_storage_from_before_the_split_moves_once_and_never_clobbers() {
    let (root, _g) = scratch("quest-migrate-quest");
    let profile = root.join("vr");
    settings_with(&profile, "true");
    std::fs::write(profile.join("flags.json"), "{}").unwrap();
    assert!(migrate_quest_storage(&profile).unwrap());
    let quest = engine_root(&profile, Build::Quest);
    assert!(quest.join("data/files/appData/GlobalBasicSettings_13.xml").is_file());
    assert!(quest.join("run/exe").is_dir());
    assert!(!profile.join("data").exists() && !profile.join("run").exists());
    assert!(profile.join("flags.json").is_file(), "account state stays at the profile level");

    // Idempotent: a second call does nothing, and a phone build's fresh
    // data/ written since is not taken for Quest storage.
    settings_with(&profile, "true");
    assert!(!migrate_quest_storage(&profile).unwrap());
    assert!(profile.join("data").is_dir());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn quest_storage_that_cannot_all_move_stays_and_is_tried_again() {
    use std::os::unix::fs::PermissionsExt;
    let (root, _g) = scratch("quest-migrate-half");
    let profile = root.join("vr");
    settings_with(&profile, "true");
    // A folder that may not be written cannot change its parent. Root may anyway.
    let mode = |mode| std::fs::set_permissions(profile.join("run"), std::fs::Permissions::from_mode(mode)).unwrap();
    mode(0o555);
    if migrate_quest_storage(&profile).is_err() {
        assert!(profile.join("data").is_dir() && !engine_root(&profile, Build::Quest).exists());
        mode(0o755);
        assert!(migrate_quest_storage(&profile).unwrap());
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The warning is for an older build only: the same one and a newer one
/// are ordinary, and a profile that has recorded nothing has nothing to
/// warn about.
#[test]
fn a_downgrade_warns_and_nothing_else_does() {
    let warned = downgrade_warning(Some("2.738.0.1397"), "2.736.0.1408").expect("older warns");
    assert!(warned.contains("last ran Roblox 2.738.0.1397"), "{warned}");
    assert!(warned.contains("Stored data"), "{warned}");
    assert!(warned.contains("has not measured"), "it must not claim a harm nobody measured: {warned}");
    assert_eq!(downgrade_warning(Some("2.738.0.1397"), "2.738.0.1397"), None, "the same build");
    assert_eq!(downgrade_warning(Some("2.736.0.1408"), "2.738.0.1397"), None, "a newer build");
    assert_eq!(downgrade_warning(None, "2.700.0.1"), None, "nothing recorded");
    // Numeric, not textual: 2.99 is older than 2.738.
    assert!(downgrade_warning(Some("2.738.0.1"), "2.99.0.1").is_some());
}

#[test]
fn the_last_build_round_trips_and_a_hand_edited_value_is_ignored() {
    let (dir, _guard) = scratch("last-build");
    assert_eq!(last_roblox_version(&dir), None);
    record_last_roblox_version(&dir, "2.738.0.1397").unwrap();
    assert_eq!(last_roblox_version(&dir).as_deref(), Some("2.738.0.1397"));
    assert!(record_last_roblox_version(&dir, "../etc").is_err());
    std::fs::write(dir.join(LAST_BUILD), "../../etc/passwd").unwrap();
    assert_eq!(last_roblox_version(&dir), None);
}

#[test]
fn clearing_stored_data_takes_every_builds_data_and_nothing_else() {
    let (root, _g) = scratch("clear");
    let profile = root.join("p");
    for d in ["data/files", "data.clearing", "quest/data", "quest/run", "rosemary/prefix/drive", "rosemary/other"] {
        std::fs::create_dir_all(profile.join(d)).unwrap();
    }
    std::fs::write(profile.join("data/files/a"), [0; 100]).unwrap();
    std::fs::write(profile.join("quest/data/v"), [0; 3]).unwrap();
    std::fs::write(profile.join("rosemary/prefix/drive/b"), [0; 20]).unwrap();
    // What an interrupted clear leaves behind. It must not block this one.
    std::fs::write(profile.join("data.clearing/old"), "x").unwrap();
    for kept in ["cookies", "flags.json", "quest/run/r", "rosemary/other/c"] {
        std::fs::write(profile.join(kept), "keep").unwrap();
    }

    assert_eq!(clear_engine_data("p"), Ok(123));

    for gone in ["data", "data.clearing", "quest/data", "rosemary/prefix", "rosemary-prefix.clearing"] {
        assert!(!profile.join(gone).exists(), "{gone} must be gone");
    }
    for kept in ["cookies", "flags.json", "quest/run/r", "rosemary/other/c"] {
        assert_eq!(std::fs::read_to_string(profile.join(kept)).unwrap(), "keep", "{kept}");
    }
    assert_eq!(clear_engine_data("new"), Ok(0), "nothing stored is not a failure");
}

#[test]
fn stored_data_is_not_cleared_under_a_client_that_has_the_profile() {
    let (root, _g) = scratch("clear-held");
    std::fs::create_dir_all(root.join("p/data")).unwrap();
    let _client = acquire("p").unwrap();
    assert!(clear_engine_data("p").unwrap_err().contains("already open"));
    assert!(root.join("p/data").exists());
}

/// The button says "this profile's data". A prefix shared through
/// `ROSEMARY_PREFIX`, or a `data` somebody linked to another disk, is not
/// this profile's to delete.
#[test]
fn clearing_stored_data_never_reaches_outside_the_profile() {
    let (root, _g) = scratch("clear-outside");
    let (profile, shared, disk) = (root.join("p"), root.join("shared"), root.join("disk"));
    for d in [&profile, &shared, &disk] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(shared.join("system.reg"), "theirs").unwrap();
    std::fs::write(disk.join("file"), "theirs").unwrap();
    std::os::unix::fs::symlink(&disk, profile.join("data")).unwrap();

    let previous = std::env::var_os("ROSEMARY_PREFIX");
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("ROSEMARY_PREFIX", &shared) };
    let cleared = clear_engine_data("p");
    match previous {
        // SAFETY: test only, see ADR-036.
        Some(v) => unsafe { std::env::set_var("ROSEMARY_PREFIX", v) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("ROSEMARY_PREFIX") },
    }

    cleared.unwrap();
    assert!(!profile.join("data").exists(), "the link itself goes");
    assert!(shared.join("system.reg").is_file(), "a shared prefix is not this profile's");
    assert!(disk.join("file").is_file(), "what the link pointed at stays");
}

#[test]
fn a_client_is_found_after_the_engine_renames_its_main_thread() {
    let root = crate::scratch("proc");
    let process = |pid: &str, comm: &str, exe: &str| {
        std::fs::create_dir_all(root.join(pid)).unwrap();
        std::fs::write(root.join(pid).join("comm"), format!("{comm}\n")).unwrap();
        let _ = std::fs::remove_file(root.join(pid).join("exe"));
        std::os::unix::fs::symlink(exe, root.join(pid).join("exe")).unwrap();
    };
    let running = || a_client_is_running_in(&root, 7);
    // Itself, under its number and as `self`.
    process("7", "cordial-run", "/usr/bin/cordial-run");
    process("self", "cordial-run", "/usr/bin/cordial-run");
    process("8", "Main", "/usr/bin/cordial-shell");
    assert!(!running());
    for exe in ["/app/bin/cordial-run", "/usr/bin/cordial-run (deleted)", "/nix/bin/.cordial-run-wrapped"] {
        process("9", "Main", exe);
        assert!(running(), "{exe}");
    }
    // And by name alone, when the link cannot say.
    process("9", "cordial-run", "/usr/bin/other");
    assert!(running());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_legacy_profile_is_moved_whole_and_made_private() {
    let (root, _g) = scratch("legacy");
    let (legacy, target) = (root.join("instances/default"), root.join("profiles/default"));
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("cookies"), "session").unwrap();
    std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(move_legacy(&legacy, target.clone(), || true), None, "not underneath a running client");
    assert!(legacy.join("cookies").is_file() && !target.exists());

    assert_eq!(move_legacy(&legacy, target.clone(), || false), Some(target.clone()));
    assert!(!legacy.exists());
    assert_eq!(std::fs::read_to_string(target.join("cookies")).unwrap(), "session");
    let mode = std::fs::metadata(&target).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "the old umask must not follow the session in");

    assert_eq!(move_legacy(&legacy, target, || false), None, "a second launch has nothing to do");
}

#[test]
fn a_legacy_profile_never_replaces_one_already_in_use() {
    let (root, _g) = scratch("legacy-both");
    let (legacy, target) = (root.join("instances/default"), root.join("profiles/default"));
    // Empty, which is the case a bare `rename` would overwrite.
    for d in [&legacy, &target] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(legacy.join("cookies"), "old").unwrap();

    assert_eq!(move_legacy(&legacy, target.clone(), || false), None);
    assert!(legacy.join("cookies").is_file(), "the old one is left where it was");
    assert!(!target.join("cookies").exists());
}
#[test]
fn sizes_read_as_a_sentence() {
    assert_eq!(human_bytes(0), "0 bytes");
    assert_eq!(human_bytes(847), "847 bytes");
    assert_eq!(human_bytes(12_400), "12.4 kB");
    assert_eq!(human_bytes(4_200_000), "4.2 MB");
}
