use super::*;
use std::io::Write;

/// Every line below is verbatim from the capture named in the module
/// comment. Hand-written approximations of a log format are how a parser
/// comes to work on the example and fail on the file.
const JOIN: &str = "2026-08-31T03:14:18.878Z,159.878708,bf08c6c0,6 [FLog::GameJoinLoadTime] \
     Report game_join_loadtime: sid:6baeb082-4060-42cf-85f4-e8282c7a8bfd, \
     clienttime:1788146058.128000021, join_time:1.2011154180000005454, referral_page:, \
     placeid:17625359962, userid:1826805362, universeid:6035872082, ";
const UDMUX: &str = "2026-08-31T03:14:18.884Z,159.884491,bf08c6c0,7 [FLog::Network] \
     UDMUX Address = 128.116.51.33, Port = 50363 | RCC Server Address = 10.60.2.168, Port = 50363";
const LEAVE: &str = "2026-08-31T03:14:53.310Z,194.310760,bd3bd6c0,6 [FLog::SingleSurfaceApp] leaveUGCGameInternal";

#[test]
fn a_join_yields_every_id_on_the_line() {
    assert_eq!(
        parse_line(JOIN),
        Some(Event::Joined { place_id: 17625359962, universe_id: 6035872082, user_id: 1826805362 })
    );
}

/// The server instance: without the job id a "Join server" button could only
/// start a new server.
#[test]
fn joining_yields_the_job_id() {
    let line = "2026-08-31T03:14:17.000Z,1,a,6 [FLog::Output] ! Joining game \
                '3182c122-8e1c-4f50-b0ac-6fb67ba0082f' place 17625359962 at 10.60.2.168";
    assert_eq!(
        parse_line(line),
        Some(Event::Joining { job_id: "3182c122-8e1c-4f50-b0ac-6fb67ba0082f".into(), place_id: 17625359962 })
    );
}

/// A plugin's template replaces only what `filled` names, so a line the game set or cleared
/// must not be in it.
#[test]
fn only_the_lines_the_game_left_alone_are_listed_as_cordials() {
    let details = crate::roblox_api::GameDetails { name: "Obby".into(), creator: "Ann".into(), root_place: None };
    let mut map = serde_json::json!({"details": "In the lobby", "state": ""}).as_object().unwrap().clone();
    fill_lines(&mut map, Some(&details));
    assert_eq!(
        serde_json::Value::Object(map),
        serde_json::json!({
            "details": "In the lobby", "state": "", "large_text": "Obby", "small_text": "Roblox",
            "cordial": {"experience": "Obby", "creator": "Ann", "filled": ["small_text", "large_text"]},
        })
    );

    let mut unresolved = serde_json::Map::new();
    fill_lines(&mut unresolved, None);
    assert_eq!(
        serde_json::Value::Object(unresolved),
        serde_json::json!({"small_text": "Roblox", "cordial": {"filled": ["small_text"]}})
    );
}

/// The job id ends up in a `roblox://` link handed to another program.
#[test]
fn a_job_id_that_is_not_a_uuid_is_refused() {
    for bad in ["short", "../../etc/passwd", "3182c122 8e1c 4f50 b0ac 6fb67ba0082f!!"] {
        let line = format!("[FLog::Output] ! Joining game '{bad}' place 1 at 10.0.0.1");
        assert_eq!(parse_line(&line), None, "{bad}");
    }
}

/// The same line carries the private `RCC Server Address`, which must not be
/// the one picked.
#[test]
fn the_server_is_the_udmux_address_and_not_the_rcc_one() {
    assert_eq!(parse_line(UDMUX), Some(Event::Server { address: "128.116.51.33".into(), port: 50363 }));
}

#[test]
fn leaving_is_recognised() {
    assert_eq!(parse_line(LEAVE), Some(Event::Left));
}

/// **A disconnect is not a leave**: close-on-leave acts on `Event::Left`, and a
/// teleport logs disconnect-shaped lines.
#[test]
fn a_disconnect_is_not_a_leave() {
    for line in [
        "2026-08-31T03:11:44.510Z,5.510133,409d16c0,6 [DFLog::SignalRCoreError] ID: 1 \
         Disconnected - Websocket error: 401 Unauthorized",
        "2026-08-31T03:14:53.338Z,194.338837,bf08c6c0,6,Info [DFLog::NetworkClient] \
         Client:Disconnect",
        "2026-08-31T03:16:55.333Z,316.333099,5b43f6c0,7 [FLog::Network] Connection lost: \
         connectMode: Peer Disconnected, timeMS:316332, connectionTime 200359",
        "2026-08-31T03:16:55.333Z,316.333221,5b43f6c0,7 [FLog::Network] Disconnection \
         Notification. Reason: 267",
        "2026-08-31T03:14:54.395Z,195.395447,bf08c6c0,7 \
         [DFLog::MegaReplicatorLogDisconnectCleanUpLog] Destroying MegaReplicator.",
    ] {
        assert_eq!(parse_line(line), None, "{line}");
    }
}

/// Ordinary log traffic must not look like anything.
#[test]
fn an_uninteresting_line_is_uninteresting() {
    for line in ["", "   ", "not a log line at all", "[FLog::Output] hello"] {
        assert_eq!(parse_line(line), None, "{line:?}");
    }
}

/// A `[BloxstrapRPC]` line is handed on whole, not decoded here.
#[test]
fn an_rpc_line_is_passed_through_for_the_protocol_module() {
    let line = "2026-08-31T03:14:18.878Z,1,a,6 [FLog::Output] [BloxstrapRPC] {\"command\":\"x\"}";
    assert_eq!(parse_line(line), Some(Event::Rpc(line.to_owned())));
}

/// A join line missing one of its two ids is not half a join.
#[test]
fn a_join_line_without_both_ids_is_not_a_join() {
    let no_universe = "[FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:1, userid:2,";
    assert_eq!(parse_line(no_universe), None);
}

/// A poll can land mid-line, and the join must not be lost.
#[test]
fn a_line_that_arrives_in_two_pieces_is_still_parsed() {
    let dir = std::env::temp_dir().join(format!("cordial-gamelog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("session.log");

    let (head, tail) = JOIN.split_at(60);
    std::fs::write(&log, head).unwrap();

    let mut w = Watcher::new(&dir);
    assert_eq!(w.poll(), Vec::new(), "half a line is not an event yet");

    std::fs::write(&log, format!("{head}{tail}\n")).unwrap();
    // The rescan is rate-limited and this is the same file, so poll again
    // directly rather than waiting a second for a scan that changes nothing.
    assert_eq!(
        w.poll(),
        vec![Event::Joined { place_id: 17625359962, universe_id: 6035872082, user_id: 1826805362 }],
        "the two halves must join up"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A game can print any bytes. The line that is not UTF-8 must be passed
/// over, and the offset must still count the file's bytes rather than the
/// longer lossy text's, or the next line is read from its middle.
#[test]
fn a_line_that_is_not_utf_8_does_not_stall_the_reading() {
    let dir = std::env::temp_dir().join(format!("cordial-gamelog-bytes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("session.log");
    let append = |bytes: &[u8]| {
        std::fs::OpenOptions::new().create(true).append(true).open(&log).unwrap().write_all(bytes).unwrap();
    };

    append(format!("{JOIN}\n").as_bytes());
    append(b"caf\xe9 \xff\xff\xff\n");
    append(format!("{LEAVE}\n").as_bytes());
    let mut w = Watcher::new(&dir);
    assert_eq!(
        w.poll(),
        vec![Event::Joined { place_id: 17625359962, universe_id: 6035872082, user_id: 1826805362 }, Event::Left]
    );
    append(format!("{LEAVE}\n").as_bytes());
    assert_eq!(w.poll(), vec![Event::Left], "the offset is off");

    // Truncated while half a line is held: the half is dropped with it.
    append(b"half a li");
    assert_eq!(w.poll(), Vec::new());
    std::fs::write(&log, format!("{LEAVE}\n")).unwrap();
    assert_eq!(w.poll(), Vec::new(), "noticing the truncation");
    assert_eq!(w.poll(), vec![Event::Left]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A poll can land inside a character, which is only damaged if it is
/// decoded before the rest of it arrives.
#[test]
fn a_character_cut_in_two_by_a_poll_survives() {
    let dir = std::env::temp_dir().join(format!("cordial-gamelog-cut-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("session.log");

    let line = "[FLog::Output] [BloxstrapRPC] caf\u{e9}";
    let (head, tail) = line.as_bytes().split_at(line.len() - 1);
    std::fs::write(&log, head).unwrap();
    let mut w = Watcher::new(&dir);
    assert_eq!(w.poll(), Vec::new());
    std::fs::write(&log, [head, tail, b"\n"].concat()).unwrap();
    assert_eq!(w.poll(), vec![Event::Rpc(line.to_owned())]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Run the parser over a whole real log. `#[ignore]` because a log carries a
/// user id and must not be committed; this is what notices a Roblox update
/// changing the lines the frozen tests above use.
///
/// ```text
/// CORDIAL_GAME_LOG=~/.var/app/org.vinegarhq.Sober/data/sober/appData/logs/<file> \
///     cargo test -p cordial-runtime --lib whole_log -- --ignored --nocapture
/// ```
#[test]
#[ignore = "needs a real engine log; set CORDIAL_GAME_LOG"]
fn whole_log_from_a_real_session() {
    let Ok(path) = std::env::var("CORDIAL_GAME_LOG") else {
        panic!("set CORDIAL_GAME_LOG to a real *_Player_*.log");
    };
    let text = std::fs::read_to_string(&path).expect("read the log");
    let (mut joins, mut leaves, mut servers, mut rpc) = (0, 0, 0, 0);
    for line in text.lines() {
        match parse_line(line) {
            Some(Event::Joined { place_id, universe_id, user_id }) => {
                joins += 1;
                println!("join   place {place_id} universe {universe_id} user {user_id}");
            }
            Some(Event::Joining { job_id, place_id }) => {
                println!("server {job_id} place {place_id}");
            }
            Some(Event::Server { address, port }) => {
                servers += 1;
                println!("server {address}:{port}");
            }
            Some(Event::Left) => {
                leaves += 1;
                println!("leave");
            }
            Some(Event::Rpc(_)) => rpc += 1,
            Some(Event::SettingsRefreshed) => println!("settings refresh finished"),
            Some(Event::FlagCacheCopied) => println!("flag cache copied"),
            None => {}
        }
    }
    println!("{} lines: {joins} joins, {leaves} leaves, {servers} servers, {rpc} rpc", text.lines().count());
    assert!(joins > 0, "no join found in {path}");
    assert!(leaves > 0, "no leave found in {path}");
}

/// **Close-on-leave is off unless asked for, and only the explicit words
/// turn it on.** Closing somebody's client is the least reversible thing
/// this crate does unprompted; a typo in the variable must read as "no".
#[test]
fn closing_on_leave_is_opt_in() {
    assert!(!close_on_leave_for(None), "absent means no");
    assert!(!close_on_leave_for(Some("0")));
    assert!(!close_on_leave_for(Some("")));
    assert!(!close_on_leave_for(Some("off")));
    assert!(!close_on_leave_for(Some("no")));
    for on in ["1", "true", "yes"] {
        assert!(close_on_leave_for(Some(on)), "{on} should turn it on");
    }
}

/// The whole chain across three modules, since a break anywhere looks the same
/// from Discord. Partial updates on purpose: the second line must still carry
/// the first's details.
#[test]
fn a_games_bloxstrap_rpc_becomes_a_presence_payload() {
    let printed = [
        r#"2026-09-01T00:10:00.000Z,1,a,6 [FLog::Output] [BloxstrapRPC] {"command":"SetRichPresence","data":{"details":"Fighting the Boss","state":"Round 3 of 5"}}"#,
        r#"2026-09-01T00:10:05.000Z,1,a,6 [FLog::Output] [BloxstrapRPC] {"command":"SetRichPresence","data":{"timeStart":1788200000}}"#,
    ];
    let mut merged = crate::bloxstrap_rpc::Presence::new();
    for line in printed {
        let Some(Event::Rpc(raw)) = parse_line(line) else {
            panic!("the watcher did not recognise {line}");
        };
        let command = crate::bloxstrap_rpc::parse_line(&raw).expect("parses").expect("is a command");
        assert!(merged.apply(command).is_none(), "neither line is launch data");
    }

    let payload = merged.to_payload();
    assert_eq!(payload["details"], "Fighting the Boss");
    assert_eq!(payload["state"], "Round 3 of 5", "the first line must survive the second");
    assert_eq!(payload["start"], 1788200000);
    assert!(payload.get("end").is_none(), "a field the game never set is absent, not null");
}

/// Leaving clears it, so one experience's presence does not outlive it.
#[test]
fn a_fresh_presence_carries_nothing() {
    let payload = crate::bloxstrap_rpc::Presence::new().to_payload();
    assert_eq!(payload, serde_json::json!({}));
}

/// The reloader's 120 s refresh: the finished line is an event, the failed
/// fetch and its following `rollout` line are not.
#[test]
fn a_refresh_is_an_event_and_a_failed_fetch_is_not() {
    let finished = "2026-08-24T02:40:30.525Z,120.525764,c616d6c0,6,Info \
         [FLog::DynamicFastVariableReloader] DynamicFastVariableReloader finished flag fetch. \
         Tombstone status: invalid";
    let failed = "2026-08-02T04:25:33.438Z,120.438156,348886c0,6,Warning \
         [FLog::DynamicFastVariableReloader] Could not fetch settings";
    let rollout = "2026-08-02T04:25:33.438Z,120.438156,348886c0,6,Info \
         [FLog::DynamicFastVariableReloader] Setting rollout time to local time";
    assert_eq!(parse_line(finished), Some(Event::SettingsRefreshed));
    let skipped = "2026-09-30T22:33:02.260Z,120,260689,61bfb6c0,6,Info \
         [FLog::DynamicFastVariableReloader] Skipping flag cache write: server channel differs \
         from current session channel, preserving prefetched cache";
    assert_eq!(parse_line(skipped), Some(Event::SettingsRefreshed), "another wording of the same refresh");
    assert_eq!(parse_line(failed), None);
    assert_eq!(parse_line(rollout), None);
}

/// The engine copies the launch settings between these two lines, so only the
/// second one says the copy is over.
#[test]
fn the_flag_cache_is_copied_once_the_file_is_being_written() {
    let before = "2026-12-29T20:26:57.702Z,2.702354,b87f96c0,6,Info [DFLog::FlagCache] \
         [FlagCache] Writing pending flag cache to disk";
    let after = "2026-12-29T20:27:10.116Z,1.116400,c15ff6c0,6,Info [DFLog::FlagCache] \
         [FlagCache] writeFlagCache: Writing flag cache file to : /data/cache/flag_cache.dat";
    assert_eq!(parse_line(before), None);
    assert_eq!(parse_line(after), Some(Event::FlagCacheCopied));
}

/// The same, through the tail: a watcher following a growing log reports
/// the refresh once, when its line is complete.
#[test]
fn the_watcher_reports_a_refresh_when_the_line_lands() {
    let dir = std::env::temp_dir().join(format!("cordial-game-log-refresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("player.log");
    let line = "2026-08-24T02:40:30.525Z,120.525764,c616d6c0,6,Info \
         [FLog::DynamicFastVariableReloader] DynamicFastVariableReloader finished flag fetch. \
         Tombstone status: invalid";
    std::fs::write(&log, "2026-08-24T02:40:30.489Z,120.4,c6,6 [FLog::Output] Settings Date header\n").unwrap();
    let mut w = Watcher::new(&dir);
    assert_eq!(w.poll(), Vec::new());
    // Half a line first: the writer is mid-line, and the event must wait.
    let (head, tail) = line.split_at(40);
    std::fs::OpenOptions::new().append(true).open(&log).unwrap().write_all(head.as_bytes()).unwrap();
    assert_eq!(w.poll(), Vec::new());
    let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    f.write_all(tail.as_bytes()).unwrap();
    f.write_all(b"\n").unwrap();
    assert_eq!(w.poll(), vec![Event::SettingsRefreshed]);
    assert_eq!(w.poll(), Vec::new(), "reported once");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An absent directory is silence: it is the ordinary case at launch.
#[test]
fn nothing_to_watch_is_not_a_failure() {
    let mut w = Watcher::new("/nonexistent/cordial/logs");
    assert_eq!(w.poll(), Vec::new());
    assert_eq!(w.poll(), Vec::new());
}
