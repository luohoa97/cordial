
/// Cordial's button is on every activity, including a game's, until it is switched off.
#[test]
fn cordials_button_is_last_and_present_by_default() {
    for (place, job) in [(None, None), (Some(1u64), None), (Some(1u64), Some("a"))] {
        let b = super::buttons_for(place, job, true);
        assert_eq!(b.last().unwrap()["label"], "Cordial on GitHub", "{place:?}/{job:?}");
        assert!(b.len() <= 2, "Discord allows two buttons, got {}", b.len());
    }
}

/// Off removes that one and not the game's. With neither, the key is absent, not empty.
#[test]
fn cordials_button_can_be_switched_off() {
    let buttons = |payload: Value| PresencePayload::parse(&payload).unwrap().to_activity().get("buttons").cloned();
    let page = json!({"label": "See game page", "url": "https://www.roblox.com/games/7"});
    assert_eq!(
        buttons(json!({"client_id": snowflake(), "place_id": 7, "cordial_button": false})),
        Some(json!([page]))
    );
    assert_eq!(buttons(json!({"client_id": snowflake(), "cordial_button": false})), None);
    assert_eq!(buttons(json!({"client_id": snowflake()})), Some(json!([super::cordial_button()])));
}

/// The user's text goes on the button it was written for, and never moves the link.
#[test]
fn a_label_changes_the_text_and_not_the_link() {
    let buttons = |extra: Value| {
        let mut payload = json!({"client_id": snowflake(), "join_label": "Come along", "page_label": "The game",
            "cordial_label": "My launcher"});
        payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let activity = PresencePayload::parse(&payload).unwrap().to_activity();
        let buttons = activity.get("buttons").and_then(Value::as_array).cloned().unwrap_or_default();
        buttons.iter().map(|b| (b["label"].clone(), b["url"].clone())).collect::<Vec<_>>()
    };
    let job = "3182c122-8e1c-4f50-b0ac-6fb67ba0082f";
    let join = format!("roblox://experiences/start?placeId=7&gameInstanceId={job}");
    let own = (json!("My launcher"), json!("https://github.com/luohoa97/cordial"));
    assert_eq!(buttons(json!({"place_id": 7, "job_id": job})), [(json!("Come along"), json!(join)), own.clone()]);
    let page = (json!("The game"), json!("https://www.roblox.com/games/7"));
    assert_eq!(buttons(json!({"place_id": 7})), [page.clone(), own.clone()]);
    assert_eq!(buttons(json!({"place_id": 7, "cordial_button": false})), [page]);
    // A job id without a place makes no button, so its label must not land on Cordial's.
    assert_eq!(buttons(json!({"job_id": job})), [own]);
    assert_eq!(buttons(json!({"cordial_button": false})), []);
}

#[test]
fn a_label_discord_would_refuse_is_refused_here() {
    let parse = |label: &str| PresencePayload::parse(&json!({"client_id": snowflake(), "join_label": label}));
    assert!(parse(&"x".repeat(32)).is_ok() && parse(&"\u{1F3AE}".repeat(16)).is_ok());
    for bad in ["", "  ", &"x".repeat(33), &"\u{1F3AE}".repeat(17)] {
        assert!(parse(bad).unwrap_err().contains("join_label"), "{bad:?}");
    }
}

/// A `placeId` on its own starts a new server, so the game page is offered instead.
#[test]
fn without_a_job_id_there_is_no_join_button() {
    let b = super::buttons_for(Some(17625359962), None, true);
    assert_eq!(b[0]["label"], "See game page");
    assert_eq!(b[0]["url"], "https://www.roblox.com/games/17625359962");
}

/// With one, the deeplink names the instance. The shape is Bloxstrap's (MIT), adapted from
/// `ActivityData.GetInviteDeeplink`.
#[test]
fn a_job_id_produces_a_join_deeplink_naming_the_instance() {
    let b = super::buttons_for(Some(17625359962), Some("3182c122-8e1c-4f50-b0ac-6fb67ba0082f"), true);
    assert_eq!(b[0]["label"], "Join server");
    assert_eq!(
        b[0]["url"],
        "roblox://experiences/start?placeId=17625359962&gameInstanceId=3182c122-8e1c-4f50-b0ac-6fb67ba0082f"
    );
}

/// The Roblox badge is an asset of Cordial's Discord application, sent by
/// name. No other unresolved key is.
#[test]
fn the_roblox_badge_goes_to_discord_by_name_and_no_other_name_does() {
    let small_image = |key: &str| {
        let payload = json!({"client_id": snowflake(), "small_image_key": key});
        PresencePayload::parse(&payload).unwrap().to_activity()["assets"].get("small_image").cloned()
    };
    assert_eq!(small_image("roblox"), Some(json!("roblox")));
    assert_eq!(small_image("cordial"), None);
}

/// Outside a game there is only Cordial's own button.
#[test]
fn the_home_screen_gets_one_button() {
    assert_eq!(super::buttons_for(None, None, true).len(), 1);
}

/// A job id from a plugin ends up in a `roblox://` link handed to another program, so it is
/// checked at the boundary.
#[test]
fn a_job_id_that_is_not_a_uuid_is_refused_at_the_payload() {
    let bad = serde_json::json!({
        "client_id": "1543200871767212062",
        "job_id": "../../etc/passwd",
    });
    let err = super::PresencePayload::parse(&bad).unwrap_err();
    assert!(err.contains("job_id"), "{err}");

    let good = serde_json::json!({
        "client_id": "1543200871767212062",
        "job_id": "3182c122-8e1c-4f50-b0ac-6fb67ba0082f",
    });
    assert!(super::PresencePayload::parse(&good).is_ok());
}
use super::*;
use std::os::unix::net::UnixListener;

fn snowflake() -> &'static str {
    "1234567890123456"
}

#[test]
fn a_payload_needs_a_numeric_client_id() {
    let bad = json!({"client_id": "not-a-snowflake", "details": "In a game"});
    assert!(PresencePayload::parse(&bad).is_err());
}

#[test]
fn a_payload_rejects_fields_discord_does_not_define() {
    // The struct is deny_unknown_fields on purpose: a plugin must not be
    // able to smuggle a field Cordial does not itself construct into
    // what eventually reaches Discord's socket.
    let bad = json!({"client_id": snowflake(), "cmd": "SOMETHING_ELSE"});
    assert!(PresencePayload::parse(&bad).is_err());
}

#[test]
fn details_over_the_discord_limit_is_refused() {
    let bad = json!({"client_id": snowflake(), "details": "x".repeat(200)});
    let e = PresencePayload::parse(&bad).unwrap_err();
    assert!(e.contains("128"), "{e}");
}

#[test]
fn a_well_formed_payload_parses() {
    let ok = json!({
        "client_id": snowflake(),
        "details": "Playing Baseplate",
        "state": "In a server",
        "start": 1_700_000_000,
        "large_image_key": "a13913198647",
    });
    let p = PresencePayload::parse(&ok).unwrap();
    assert_eq!(p.client_id, snowflake());
    assert_eq!(p.details.as_deref(), Some("Playing Baseplate"));
}

/// A key Cordial resolved becomes the picture; any other is nothing.
#[test]
fn a_resolved_key_becomes_the_image_and_an_unknown_one_is_ignored() {
    super::remember_image("a13913198647", "https://tr.rbxcdn.com/180DAY-abc/420/420/Image/Png/noFilter");

    let payload = PresencePayload::parse(&json!({
        "client_id": snowflake(),
        "large_image_key": "a13913198647",
        "large_text": "Game: Crossroads",
    }))
    .unwrap();
    let assets = &payload.to_activity()["assets"];
    assert_eq!(assets["large_image"], "https://tr.rbxcdn.com/180DAY-abc/420/420/Image/Png/noFilter");
    assert_eq!(assets["large_text"], "Game: Crossroads");

    // **The property that replaces host-checking a URL.** A plugin can
    // send any key it likes; one Cordial never issued resolves to nothing,
    // so there is no string it can send that becomes a link.
    let invented = PresencePayload::parse(&json!({
        "client_id": snowflake(),
        "large_image_key": "notakeycordialissued",
    }))
    .unwrap();
    assert!(
        invented.to_activity()["assets"]["large_image"].is_null(),
        "an unresolved key must not become an image"
    );
}

#[test]
fn a_key_that_is_not_key_shaped_is_refused() {
    for bad in ["../../evil", "1&x=2", "http://example.com/x.png", "a13913198647 ", &"a".repeat(41)] {
        let e = PresencePayload::parse(&json!({"client_id": snowflake(), "large_image_key": bad})).unwrap_err();
        assert!(e.contains("key"), "{bad:?} gave: {e}");
    }
}

/// **Cleared is not the same as never set.** A game that clears its image
/// must get no picture, not Cordial's icon back.
#[test]
fn a_cleared_image_writes_no_key() {
    let payload = PresencePayload::parse(&json!({"client_id": snowflake(), "large_image_key": ""})).unwrap();
    let activity = payload.to_activity();
    assert!(activity["assets"]["large_image"].is_null(), "a cleared image must not become a URL: {activity}");
}

/// A game clears a line by setting it to `""`, which arrives here as an empty string.
#[test]
fn a_cleared_line_is_left_out_of_the_activity() {
    let payload = json!({"client_id": snowflake(), "details": "", "state": "In a lobby"});
    let activity = PresencePayload::parse(&payload).unwrap().to_activity();
    assert!(activity.get("details").is_none(), "a cleared line must not be sent: {activity}");
    assert_eq!(activity["state"], "In a lobby");

    let payload = json!({"client_id": snowflake(), "details": "Round 3", "state": ""});
    let activity = PresencePayload::parse(&payload).unwrap().to_activity();
    assert_eq!(activity["details"], "Round 3");
    assert!(activity.get("state").is_none(), "a cleared line must not be sent: {activity}");
}

#[test]
fn text_of_one_character_is_left_out_of_the_activity() {
    let payload = json!({"client_id": snowflake(), "details": "5", "state": "ab", "large_text": "x",
        "small_text": "y"});
    let activity = PresencePayload::parse(&payload).unwrap().to_activity();
    assert!(activity.get("details").is_none(), "{activity}");
    assert_eq!(activity["state"], "ab");
    assert!(activity["assets"]["large_text"].is_null(), "{activity}");
    assert!(activity["assets"]["small_text"].is_null(), "{activity}");
}

/// Stands in for Discord: accepts one connection, answers the handshake and reports the
/// `SET_ACTIVITY` frame. Not a substitute for watching a real Discord client.
fn spawn_fake_discord(path: PathBuf) -> std::sync::mpsc::Receiver<(u32, Value)> {
    let listener = UnixListener::bind(&path).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (op, body) = read_frame(&mut stream).unwrap();
        assert_eq!(op, OP_HANDSHAKE);
        let handshake: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(handshake["v"], 1);
        tx.send((op, handshake)).unwrap();
        // Acknowledge the handshake the way Discord does, so
        // DiscordPresence::ensure_connected's read_frame does not hang.
        write_frame(&mut stream, OP_FRAME, &json!({"evt": "READY"})).unwrap();

        let (op, body) = read_frame(&mut stream).unwrap();
        let cmd: Value = serde_json::from_slice(&body).unwrap();
        tx.send((op, cmd)).unwrap();
        write_frame(&mut stream, OP_FRAME, &json!({"evt": null})).unwrap();
    });
    rx
}

#[test]
fn presence_set_speaks_discords_framing_to_a_local_socket() {
    let dir = std::env::temp_dir().join(format!("cordial-discord-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket_path = dir.join("discord-ipc-0");

    let rx = spawn_fake_discord(socket_path.clone());

    let mut presence = DiscordPresence::under(Some(dir.clone()));
    let payload = PresencePayload::parse(&json!({
        "client_id": snowflake(),
        "details": "Playing Baseplate",
        "state": "In a server",
    }))
    .unwrap();
    presence.set(&payload).expect("the fake Discord should accept a well-formed activity");

    let (op, handshake_body) = rx.recv().unwrap();
    assert_eq!(op, OP_HANDSHAKE);
    assert_eq!(handshake_body["client_id"], snowflake());

    let (op, activity_frame) = rx.recv().unwrap();
    assert_eq!(op, OP_FRAME);
    assert_eq!(activity_frame["cmd"], "SET_ACTIVITY");
    assert_eq!(activity_frame["args"]["activity"]["details"], "Playing Baseplate");
    assert_eq!(activity_frame["args"]["activity"]["state"], "In a server");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A fake Discord that refuses the activity the way the real one does.
fn spawn_refusing_discord(path: PathBuf) -> std::sync::mpsc::Receiver<Value> {
    let listener = UnixListener::bind(&path).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_frame(&mut stream).unwrap();
        write_frame(&mut stream, OP_FRAME, &json!({"evt": "READY"})).unwrap();

        let (_, body) = read_frame(&mut stream).unwrap();
        tx.send(serde_json::from_slice(&body).unwrap()).unwrap();
        // The shape Discord answers with when it will not store the
        // activity: a perfectly well-formed frame that happens to say no.
        write_frame(
            &mut stream,
            OP_FRAME,
            &json!({
                "cmd": "SET_ACTIVITY",
                "evt": "ERROR",
                "data": {"code": 4000, "message": "Invalid activity"},
            }),
        )
        .unwrap();
    });
    rx
}

/// Discord refuses an activity with a well-formed reply, which must not read as success.
#[test]
fn a_refused_activity_is_reported_as_a_failure() {
    let dir = std::env::temp_dir().join(format!("cordial-discord-refuse-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let rx = spawn_refusing_discord(dir.join("discord-ipc-0"));

    let mut presence = DiscordPresence::under(Some(dir.clone()));
    let payload = PresencePayload::parse(&json!({"client_id": snowflake()})).unwrap();
    let err = presence.set(&payload).expect_err("Discord said ERROR, so this must not report success");

    // The message carries Discord's own words, because "it failed" without
    // them sends the reader back to a packet capture.
    assert!(err.contains("refused"), "got: {err}");
    assert!(err.contains("4000"), "Discord's code must survive: {err}");
    assert!(err.contains("Invalid activity"), "Discord's message must survive: {err}");

    // And the activity really was sent -- this is a refusal, not a
    // failure to transmit.
    assert_eq!(rx.recv().unwrap()["cmd"], "SET_ACTIVITY");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn presence_set_fails_cleanly_when_nothing_is_listening() {
    // The normal case: Discord is not running. This must return an
    // error promptly, not hang and not panic.
    let dir = std::env::temp_dir().join(format!("cordial-discord-absent-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut presence = DiscordPresence::under(Some(dir.clone()));
    let payload = PresencePayload::parse(&json!({"client_id": snowflake()})).unwrap();
    let err = presence.set(&payload).expect_err("nothing is listening on any candidate socket");
    assert!(err.contains("not running"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}
