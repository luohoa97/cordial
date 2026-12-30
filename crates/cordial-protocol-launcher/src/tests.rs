use super::*;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cordial-session-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A runtime that answers `hello` with `reply_line` (the id filled in) and
/// then says nothing, so what is under test is the launcher.
fn answering(dir: &Path, reply: impl FnOnce(u64) -> String + Send + 'static) -> std::thread::JoinHandle<()> {
    answering_for(dir, Duration::from_millis(400), reply)
}

/// As [`answering`], holding the connection open for `hold` afterwards.
fn answering_for(
    dir: &Path,
    hold: Duration,
    reply: impl FnOnce(u64) -> String + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let listener: UnixListener = socket::bind(dir).unwrap();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
        let id = match decode_line(&line).unwrap() {
            Frame::Request(r) => r.id,
            other => panic!("{other:?}"),
        };
        (&stream).write_all(reply(id).as_bytes()).unwrap();
        // Held open until the launcher is done with it.
        std::thread::sleep(hold);
    })
}

fn hello_reply(id: u64, major: u32, runtime_id: &str) -> String {
    format!(
        "{{\"id\":{id},\"ok\":true,\"p\":{{\"protocol\":{{\"major\":{major},\"minor\":0}},\"runtime\":{{\"id\":\"{runtime_id}\",\"version\":\"1\"}},\"client\":{{\"name\":\"x\",\"version\":\"1\",\"build\":\"1\"}},\"caps\":{{\"lifecycle\":1}}}}}}\n"
    )
}

/// A runtime that answers `state.get` with `state`, writing the events
/// `before` ahead of the reply and `after` once the next question has come,
/// which is after the launcher has taken the reply in.
fn reporting(
    dir: &Path,
    before: Vec<(&'static str, Value)>,
    state: Value,
    after: Vec<(&'static str, Value)>,
) -> std::thread::JoinHandle<()> {
    let listener: UnixListener = socket::bind(dir).unwrap();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
        let mut asked = |m: &str| match decode_line(&lines.next().unwrap().unwrap()).unwrap() {
            Frame::Request(r) if r.m == m => r.id,
            other => panic!("wanted {m}, got {other:?}"),
        };
        let send = |f: Frame| (&stream).write_all(encode_line(&f).as_bytes()).unwrap();
        let mut n = 0;
        let mut events = |list: Vec<(&str, Value)>| {
            for (name, p) in list {
                n += 1;
                send(Frame::Event(Event::new(name, n, p)));
            }
        };
        let id = asked(names::HELLO);
        let caps = serde_json::json!({"lifecycle":1,"state":1,"settings":1,"events.core":1,"events.presence":1});
        let hello = serde_json::json!({
            "protocol": {"major":1,"minor":0},
            "runtime": {"id": BUILTIN_RUNTIME_ID, "version": "1"},
            "client": {"name":"x","version":"1","build":"1"},
            "caps": caps,
        });
        send(Frame::Reply(Reply::ok(id, hello)));
        let id = asked(names::STATE_GET);
        events(before);
        send(Frame::Reply(Reply::ok(id, state)));
        let id = asked(names::SETTINGS_GET);
        events(after);
        send(Frame::Reply(Reply::ok(id, serde_json::json!({"values":{},"declared":{}}))));
        // Held open until the launcher hangs up.
        let _ = lines.next();
    })
}

/// Open a link, keeping the name of every event `on_event` is given.
fn open_hearing(dir: &Path) -> (Link, Arc<Mutex<Vec<String>>>) {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let mut o = OpenOptions::new("abcd1234");
    let into = heard.clone();
    o.on_event = Arc::new(move |ev| into.lock().unwrap().push(ev.ev.clone()));
    (Link::open(dir, o).unwrap(), heard)
}

#[test]
fn an_event_heard_before_the_state_reply_is_not_undone_by_it() {
    let dir = scratch("overtaken");
    let before = vec![
        (names::SESSION_STATE, serde_json::json!({"signed_in":true,"user_id":7})),
        (names::GAME_LEFT, serde_json::json!({"at":2})),
    ];
    let older = serde_json::json!({
        "session_state": {"signed_in":false},
        "game_joined": {"place_id":1,"at":1},
        "game_presence": {"details":"Obby"},
        "engine_version": {"version":"1"},
    });
    let server = reporting(&dir, before, older, Vec::new());
    let (link, _) = open_hearing(&dir);
    let snap = link.snapshot();
    assert_eq!(snap.session_state.and_then(|s| s.user_id), Some(7), "the event is the newer of the two");
    assert!(snap.game_joined.is_none() && snap.game_presence.is_none(), "leaving is not undone");
    assert_eq!(snap.engine_version.map(|v| v.version).as_deref(), Some("1"), "what no event said is taken");
    drop(link);
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_only_the_state_reply_says_reaches_on_event_once_and_leaving_never() {
    let dir = scratch("replay");
    let join = serde_json::json!({"place_id":1,"at":1});
    let user = serde_json::json!({"signed_in":true,"user_id":7});
    let presence = serde_json::json!({"details":"Obby"});
    let state = serde_json::json!({
        "engine_version": {"version":"1"},
        "game_joined": join,
        "session_state": user,
        "game_presence": presence,
    });
    // The runtime writing late what the reply already held, then something new.
    let after = vec![
        (names::GAME_JOINED, join),
        (names::SESSION_STATE, user),
        (names::GAME_PRESENCE, presence),
        (names::GAME_PRESENCE, serde_json::json!({"details":"Lobby"})),
    ];
    let server = reporting(&dir, Vec::new(), state, after);
    let (link, heard) = open_hearing(&dir);
    let wanted =
        [names::ENGINE_VERSION, names::GAME_JOINED, names::SESSION_STATE, names::GAME_PRESENCE, names::GAME_PRESENCE];
    assert_eq!(*heard.lock().unwrap(), wanted);
    drop(link);
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    // A `game.left` in the reply is state, not news: it can end the game.
    let dir = scratch("replay-left");
    let server = reporting(&dir, Vec::new(), serde_json::json!({"game_left":{"at":2}}), Vec::new());
    let (link, heard) = open_hearing(&dir);
    assert!(heard.lock().unwrap().is_empty(), "{:?}", heard.lock().unwrap());
    assert!(link.snapshot().game_left.is_some());
    drop(link);
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_handshake_with_another_runtime_than_the_one_started_is_refused() {
    let dir = scratch("identity");
    let server = answering(&dir, |id| hello_reply(id, 1, "org.example.someone-else"));
    let err = Link::open(&dir, OpenOptions::new("abcd1234")).err().expect("refused");
    assert!(err.to_string().contains("someone-else"), "{err}");
    server.join().unwrap();

    // Control: with the right id the same exchange is accepted.
    let server = answering(&dir, |id| hello_reply(id, 1, BUILTIN_RUNTIME_ID));
    let link = Link::open(&dir, OpenOptions::new("abcd1234")).expect("accepted");
    assert_eq!(link.established().runtime.id, BUILTIN_RUNTIME_ID);
    drop(link);
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_runtime_on_another_major_is_refused_and_named() {
    let dir = scratch("major");
    let server = answering(&dir, |id| hello_reply(id, 2, BUILTIN_RUNTIME_ID));
    let err = Link::open(&dir, OpenOptions::new("abcd1234")).err().expect("refused");
    assert!(err.to_string().contains("major 2"), "{err}");
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A client that is crashing or exiting can still accept a connection: the
/// launcher reconnects the moment its link drops and meets the dying process.
#[test]
fn a_runtime_that_goes_away_before_answering_is_unreachable_and_not_a_refusal() {
    // One byte read leaves the hello unread, which arrives as a reset; the
    // whole line read arrives as an end of file.
    for read_all in [false, true] {
        let dir = scratch(if read_all { "gone-eof" } else { "gone-reset" });
        let listener = socket::bind(&dir).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            if read_all {
                BufReader::new(stream).read_line(&mut String::new()).unwrap();
            } else {
                std::io::Read::read_exact(&mut &stream, &mut [0]).unwrap();
            }
        });
        let err = Link::open(&dir, OpenOptions::new("abcd1234")).err().expect("no reply");
        assert!(matches!(err, OpenError::Unreachable(_)), "read_all {read_all}: {err:?}");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn an_absent_socket_is_unreachable_and_not_a_failed_exchange() {
    let dir = scratch("absent");
    let err = Link::open(&dir, OpenOptions::new("abcd1234")).err().unwrap();
    assert!(matches!(err, OpenError::Unreachable(_)), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_runtime_that_never_answers_is_a_failure_in_two_seconds() {
    let dir = scratch("silent");
    let listener = socket::bind(&dir).unwrap();
    let (gave_up, held_until) = std::sync::mpsc::channel::<()>();
    let held = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        // Open until the launcher gives up, or long enough to show it never did.
        let _ = held_until.recv_timeout(Duration::from_secs(30));
        drop(stream);
    });
    let started = Instant::now();
    let err = Link::open(&dir, OpenOptions::new("abcd1234")).err().unwrap();
    // Its own two seconds, with room for a loaded machine.
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert!(err.to_string().contains("no reply"), "{err}");
    gave_up.send(()).unwrap();
    held.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_request_with_no_reply_is_an_error_and_not_a_success() {
    let dir = scratch("noreply");
    // Held open past the two seconds, or what is observed is the connection
    // closing and not a reply that never came.
    let server = answering_for(&dir, Duration::from_millis(3000), |id| hello_reply(id, 1, BUILTIN_RUNTIME_ID));
    let link = Link::open(&dir, OpenOptions::new("abcd1234")).unwrap();
    // The runtime above says nothing else, and `lifecycle` does not offer
    // settings, so ask for something it was never going to answer.
    let started = Instant::now();
    let err = link.call("x-test.silence", msg::empty()).unwrap_err();
    assert!(err.contains("no reply"), "{err}");
    assert!(started.elapsed() >= Duration::from_millis(1900));
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn session_directories_are_listed_by_name_and_other_things_are_left() {
    let profile = scratch("list");
    let one = SessionDir::create(&profile).unwrap();
    assert!(one.dir.is_dir());
    std::fs::create_dir_all(profile.join("runtime/notes")).unwrap();
    let two = SessionDir::create(&profile).unwrap();
    // Creating one removes the stale ones that were there, which is safe
    // only because the caller holds the profile lock.
    assert!(!one.dir.exists(), "the stale session is gone");
    assert!(two.dir.is_dir());
    assert!(profile.join("runtime/notes").is_dir(), "a directory that is not a session is left alone");
    assert_eq!(list_sessions(&profile.join("runtime")), vec![two]);
    let _ = std::fs::remove_dir_all(&profile);
}
