use super::*;

/// Two later starts that only handed over to the open launcher.
#[test]
fn the_session_being_reported_is_never_crowded_out() {
    let file = |name: &str| PathBuf::from(name);
    let files = vec![file("cordial-3.log"), file("cordial-2.log"), file("cordial-1.log")];
    let chosen = chosen_sessions(Some(file("cordial-1.log")), files.clone());
    assert_eq!(chosen, [file("cordial-1.log"), file("cordial-3.log")]);
    assert_eq!(chosen_sessions(None, files), [file("cordial-3.log"), file("cordial-2.log")]);
}

fn identity() -> Identity {
    Identity {
        home: Some("/home/alice".into()),
        os_user: Some("alice".into()),
        profiles: vec!["default".into(), "AliceMain".into()],
    }
}

fn redactor() -> Redactor {
    Redactor::new(identity())
}

// Lines below are the shapes the repository's own tests and docs already use
// (`cookies.rs`, `deeplink.rs`, `game_log.rs`, `input.rs`); the secrets in them
// are synthetic.

#[test]
fn a_session_cookie_value_goes_in_every_shape_it_is_printed() {
    let r = redactor();
    for line in [
        ".ROBLOSECURITY=xxx; path=/",
        ".ROBLOSECURITY=super-secret-value",
        "#HttpOnly_.roblox.com\tTRUE\t/\tFALSE\t0\t.ROBLOSECURITY\tsuper-secret-value",
        r#"{"name":".ROBLOSECURITY","value":"_|WARNING:-DO-NOT-SHARE-THIS.--Sharing-this-will-allow-someone-to-log-in-as-you|_CAEaAhAB"}"#,
        "Cookie: RBXEventTrackerV2=x; .ROBLOSECURITY=super-secret-value; other=1",
        "Set-Cookie: .ROBLOSECURITY=super-secret-value; domain=.roblox.com",
        "x-csrf-token: AbCdEf123456",
        "Authorization: Bearer super-secret-value",
    ] {
        let out = r.redact_line(line);
        for secret in ["xxx", "super-secret-value", "_|WARNING", "CAEaAhAB", "AbCdEf123456"] {
            assert!(!out.contains(secret), "{secret:?} survived in {out:?} (from {line:?})");
        }
        assert!(out.contains("<redacted>"), "{out:?}");
    }
}

#[test]
fn a_launch_link_loses_its_ticket_and_keeps_its_shape() {
    let r = redactor();
    let line = "roblox-player:1+launchmode:play+gameinfo:SYNTHETIC-NOT-A-TICKET\
                +placelauncherurl:https%3A%2F%2Fassetgame.roblox.com%2Fgame%2FPlaceLauncher.ashx%3Frequest%3DRequestGame%26placeId%3D1818\
                +launchtime:1754179200000+browsertrackerid:1";
    let out = r.redact_line(line);
    assert!(!out.contains("SYNTHETIC"), "{out}");
    assert!(!out.contains("RequestGame"), "{out}");
    assert!(out.contains("launchmode:play") && out.contains("launchtime:1754179200000"), "{out}");
}

#[test]
fn an_authentication_url_keeps_its_path_and_loses_its_query() {
    let r = redactor();
    let out = r.redact_line(
        "fetching https://assetgame.roblox.com/game/PlaceLauncher.ashx?request=RequestGame&browserTrackerId=1&placeId=1818&auth=abc123 now",
    );
    assert_eq!(out, "fetching https://assetgame.roblox.com/game/PlaceLauncher.ashx?<query removed> now");
    let out = r.redact_line("GET https://bob:hunter2@example.com/v1/x#frag done");
    assert_eq!(out, "GET https://example.com/v1/x#<removed> done");
    // No query, nothing to say about it.
    assert_eq!(
        r.redact_line("see https://github.com/luohoa97/cordial/issues"),
        "see https://github.com/luohoa97/cordial/issues"
    );
}

#[test]
fn ids_and_names_get_one_placeholder_each_across_every_source() {
    let mut r = redactor();
    let join = "[FLog::GameJoinLoadTime] Report game_join_loadtime: sid:6baeb082, clienttime:1.2, join_time:1.2011154180, referral_page:, \
                placeid:17625359962, userid:1826805362, universeid:6035872082,";
    let other = r#"profile response {"userId":1826805362,"username":"BlockyBuilder99","displayName":"Blocky Builder"}"#;
    let later = "welcome BlockyBuilder99 (1826805362) at https://users.roblox.com/v1/users/1826805362/status";
    for t in [join, other, later] {
        r.learn(t);
    }
    let a = r.redact_line(join);
    let b = r.redact_line(other);
    let c = r.redact_line(later);
    for out in [&a, &b, &c] {
        assert!(!out.contains("1826805362"), "{out}");
        assert!(!out.contains("BlockyBuilder99"), "{out}");
    }
    assert!(a.contains("userid:<user-id-1>"), "{a}");
    assert!(a.contains("placeid:17625359962"), "a place is not a person: {a}");
    assert!(b.contains(r#""userId":<user-id-1>"#) || b.contains(r#""userId":"<user-id-1>""#), "{b}");
    assert!(b.contains("<username-1>"), "{b}");
    assert_eq!(c, "welcome <username-1> (<user-id-1>) at https://users.roblox.com/v1/users/<user-id-1>/status");
}

/// `game_log.rs` once wrote this id after a bare "as", which no key names, so it
/// reached the session file. Nothing has been learnt here, as on a first join.
#[test]
fn the_join_line_loses_its_user_id_and_keeps_its_place() {
    let line = "2026-12-24T10:00:30.000-05:00  INFO game: joined place 1818 (universe 13058) user_id=1234567890";
    let out = redactor().redact_line(line);
    assert_eq!(out, line.replace("1234567890", "<user-id>"));
}

#[test]
fn an_id_in_a_web_address_goes_without_being_learnt_first() {
    let out = redactor().redact_line("opening https://www.roblox.com/users/1234567890/profile");
    assert_eq!(out, "opening https://www.roblox.com/users/<user-id>/profile");
}

/// `--play` and `cordial-run` print the refusal whole, for whoever ran them.
#[test]
fn what_a_vpn_check_printed_is_left_out() {
    let refusal = cordial_host_core::network::Refusal::CheckFailed {
        command: "my-vpn status".into(),
        code: "1".into(),
        detail: format!("\n{}IPv4: 203.0.113.7", cordial_host_core::network::CHECK_OUTPUT),
    };
    let out = redactor().redact(&refusal.to_string());
    assert!(out.contains("my-vpn status exited 1"), "{out}");
    assert!(!out.contains("203.0.113.7"), "{out}");
}

#[test]
fn typed_text_is_withheld_but_its_length_is_kept() {
    let r = redactor();
    // `input::text` traced without the show-passwords switch: a length only.
    let counted = "[cordial] key down keysym=0x61 text=<1 bytes, 1 chars> keycode=Some(29) focus=None";
    assert_eq!(r.redact_line(counted), counted);
    // With `CORDIAL_TRACE_TEXT_SHOW_PASSWORDS`, or the accessibility trace.
    let shown = r#"[cordial] key down keysym=0x61 text="hunter2" keycode=Some(29)"#;
    let out = r.redact_line(shown);
    assert!(!out.contains("hunter2") && out.contains(r#"text="<withheld>""#), "{out}");
    let acc = r#"[accessibility] event type=16 class="android.widget.EditText" text="my password is swordfish""#;
    assert!(!r.redact_line(acc).contains("swordfish"));
}

#[test]
fn the_text_entry_target_is_not_a_key_and_text_inside_the_message_still_is() {
    let r = redactor();
    let line = "DEBUG input::text: InputConnection registered with the engine";
    assert_eq!(r.redact_line(line), line);
    for typed in ["TRACE input::text: box text=\"swordfish\"", "TRACE input::text: text: swordfish"] {
        assert!(!r.redact_line(typed).contains("swordfish"), "{typed}");
    }
}

/// The redactor reads `word: value` as a key and its value, so a target that
/// looks like one costs every line of it the first word.
#[test]
fn no_log_target_is_read_as_a_key() {
    let r = redactor();
    for target in [
        "accessibility",
        "assets",
        "audio",
        "battery",
        "bridge",
        "clipboard",
        "cordial",
        "ctl",
        "deeplink",
        "devctl",
        "disk",
        "display",
        "engine",
        "flags",
        "fonts",
        "game",
        "gamemode",
        "graphics",
        "health",
        "hitch",
        "input",
        "input::gamepad",
        "input::keys",
        "input::mouse",
        "input::text",
        "input::touch",
        "input::wheel",
        "instr",
        "jni",
        "launch",
        "linker",
        "linking",
        "live",
        "local_storage",
        "looper",
        "media",
        "native",
        "param_reads",
        "permissions",
        "plugins",
        "presence",
        "profile",
        "report",
        "roblox",
        "secrets",
        "session",
        "settings",
        "startup",
        "stats",
        "update",
        "vulkan",
        "wayland",
        "webview",
        "window",
        "xr",
    ] {
        let line = format!("2026-12-21T13:37:52.580-05:00  INFO {target}: first word stays");
        assert_eq!(r.redact_line(&line), line);
    }
}

#[test]
fn chat_channels_and_session_narration_are_replaced_whole() {
    let r = redactor();
    assert_eq!(
        r.redact_line("12:00:00.000 [FLog::ClientChat] <BlockyBuilder99> hi everyone, my address is 1 Main St"),
        "12:00:00.000 [FLog::ClientChat] (message withheld)"
    );
    assert_eq!(r.redact_line("  [identity] signed in; saved to /home/alice/x (username 12 bytes)"), SESSION_MARKER);
    assert_eq!(r.redact_line("  [cookies] roblox.com: saved 3 domain(s), 412 bytes to /home/alice/c"), SESSION_MARKER);
    // By target too, with or without the stamp and the game's label.
    for line in [
        "2026-12-22T16:40:21.303-05:00  INFO identity: nativeIsLuaLoginEnabled() -> true",
        "2026-12-22T16:40:21.303-05:00 [game 2]  WARN cookies: www.roblox.com set failed",
        "[game 2] DEBUG cookies: www.roblox.com set ok",
    ] {
        assert_eq!(r.redact_line(line), SESSION_MARKER, "{line}");
    }
    let other = "2026-12-22T16:40:21.303-05:00 [game 2]  INFO audio: no cookies: here";
    assert!(!is_session_line(other));
    // An ordinary engine line is untouched.
    let ordinary = "[FLog::SingleSurfaceApp] leaveUGCGameInternal";
    assert_eq!(r.redact_line(ordinary), ordinary);
}

#[test]
fn chat_on_dynamic_and_synced_channels_is_withheld_too() {
    let r = redactor();
    for channel in [
        "[DFLog::TextChatFiltering]",
        "[DFLog::FilterAndTranslateChatMessage]",
        "[SFLog::Chat]",
        "[FLog::ShareLinkHandler]",
    ] {
        let line = format!("12:00:00.000 {channel} my address is 1 Main St");
        assert_eq!(r.redact_line(&line), format!("12:00:00.000 {channel} (message withheld)"));
    }
}

#[test]
fn the_machine_owner_and_profile_names_are_not_in_paths() {
    let r = redactor();
    let out = r.redact_line(
        "log at /home/alice/.local/share/cordial/instances/AliceMain/data/files/appData/logs/x_last.log for alice",
    );
    assert!(!out.contains("alice") && !out.contains("AliceMain"), "{out}");
    assert!(out.contains("~/.local/share/cordial/instances/<profile>/data"), "{out}");
    // The stock profile name is information, not identity.
    assert!(r.redact_line("/x/instances/default/data").contains("instances/default/"));
    let flat = r.redact_line("opened /var/home/bob/Projects/x");
    assert!(flat.contains("/home/<user>/"), "{flat}");
}

#[test]
fn a_short_profile_name_goes_where_a_line_gives_one() {
    let r = Redactor::new(Identity { profiles: vec!["al".into()], ..Identity::default() });
    let line = "WARN launch: “al” and \"al\", --profile al --run 0; al is in several";
    assert_eq!(
        r.redact_line(line),
        "WARN launch: “<profile>” and \"<profile>\", --profile <profile> --run 0; al is in several"
    );
}

/// `user` and `main` are common ones. The home folder still goes.
#[test]
fn a_name_that_is_a_word_does_not_mangle_ordinary_lines() {
    let named = |user: &str| {
        Redactor::new(Identity {
            home: Some(format!("/home/{user}")),
            os_user: Some(user.into()),
            profiles: vec!["main".into()],
        })
    };
    for user in ["user", "deck", "main", "startup"] {
        let r = named(user);
        for line in ["INFO startup: app start as a signed-in user", "WARN looper: the main loop has not run for 5s"] {
            assert_eq!(r.redact_line(line), line, "{user}");
        }
        let out = r.redact_line(&format!("/home/{user}/x and /var/home/{user}/x on profile \"main\""));
        assert_eq!(out, "~/x and /var~/x on profile \"<profile>\"");
    }
    assert_eq!(named("bob").redact_line("for bob"), "for <os-user>");
}

#[test]
fn a_profile_folder_loses_its_name_even_if_that_is_a_word() {
    let r = Redactor::new(Identity { profiles: vec!["main".into(), "al".into()], ..Identity::default() });
    for name in ["main", "al", "deleted-since"] {
        let out = r.redact_line(&format!("could not enter /x/cordial/profiles/{name}/files: gone"));
        assert_eq!(out, "could not enter /x/cordial/profiles/<profile>/files: gone");
        assert_eq!(r.redact_line(&out), out);
    }
    for kept in ["/x/cordial/profiles/default/files", "/interaction_profiles/oculus/touch_controller"] {
        assert_eq!(r.redact_line(kept), kept);
    }
}

#[test]
fn a_second_pass_changes_nothing() {
    for user in ["query", "username", "redacted", "alice"] {
        let mut r = Redactor::new(Identity { os_user: Some(user.into()), ..Identity::default() });
        r.learn("userid:1826805362, username: BlockyBuilder99");
        let once = r.redact("alice 1826805362 BlockyBuilder99 token=abc https://example.com/x?y=z <alice>");
        assert_eq!(r.redact(&once), once);
    }
    let out = Redactor::new(identity()).redact_line("written by Alice <alice>");
    assert_eq!(out, "written by Alice <<os-user>>", "only Cordial's own placeholders are left alone");
}

#[test]
fn ordinary_diagnostics_survive_the_pass() {
    let r = redactor();
    let block = "Cordial   0.11.0 (0fdbb4425)\nInstall   rpm\nRoblox    2.736.1408 (fetched by Cordial)\n\
                 System    Linux host 7.1.8-200.fc44.x86_64 x86_64 GNU/Linux\nDistro    Fedora Linux 44\nSession   wayland (GNOME)\n";
    assert_eq!(r.redact(block), block);
    // The web window's own lines, whose words are close to the redactor's keys.
    let check = " INFO webview: session: cookies accepted NoThirdParty, tracking prevention off, stored on disk no, native-bridge User-Agent on\n \
                 INFO webview: press 2: held 8.0 s, 6 s after opening, released; window LOST FOCUS; pointer stayed on the page; answers to requests since: captcha.px-cdn.net 403\n";
    assert_eq!(r.redact(check), check);
}

#[test]
fn engine_logs_are_the_newest_last_logs_and_a_long_one_is_cut_to_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let mk = |name: &str, age: u64, body: &str| {
        let p = dir.path().join(name);
        std::fs::write(&p, body).unwrap();
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
    };
    mk("2.734.0.917_20260801T000000Z_Player_aaaaa_last.log", 300, "oldest\n");
    mk("2.734.0.917_20260802T000000Z_Player_bbbbb_last.log", 200, "middle\n");
    mk("2.734.0.917_20260803T000000Z_Player_ccccc_last.log", 100, "newest\n");
    mk("2.734.0.917_20260804T000000Z_Player_ddddd.log", 1, "still being written\n");
    mk("notes.txt", 1, "not a log\n");
    let names: Vec<String> =
        newest_engine_logs(dir.path()).iter().map(|p| p.file_name().unwrap().to_str().unwrap().to_string()).collect();
    assert_eq!(
        names,
        ["2.734.0.917_20260803T000000Z_Player_ccccc_last.log", "2.734.0.917_20260802T000000Z_Player_bbbbb_last.log"]
    );

    // With nothing rotated yet, the live log is better than none.
    let only = tempfile::tempdir().unwrap();
    std::fs::write(only.path().join("x_Player_y.log"), "live\n").unwrap();
    assert_eq!(newest_engine_logs(only.path()).len(), 1);
    assert!(newest_engine_logs(&only.path().join("missing")).is_empty());

    let big = dir.path().join("big.log");
    let line = "0123456789abcdef0123456789abcdef\n";
    std::fs::write(&big, line.repeat((LOG_BYTES as usize / line.len()) + 100)).unwrap();
    let (text, cut) = read_tail(&big, LOG_BYTES).unwrap();
    assert!(cut && text.len() as u64 <= LOG_BYTES && text.starts_with("0123"), "{} {cut}", text.len());
}

#[test]
fn the_macos_clients_logs_are_collected_and_a_link_out_of_the_prefix_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("rosemary/prefix/root/Users/someone/Library/Logs/Roblox");
    std::fs::create_dir_all(logs.join("crashes")).unwrap();
    std::fs::write(logs.join("0.1_Player_aaaaa_last.log"), "from the mac client\n").unwrap();
    std::fs::write(logs.join("crashes/dump_last.log"), "crash\n").unwrap();
    std::fs::write(dir.path().join("private"), "not a log\n").unwrap();
    std::os::unix::fs::symlink(dir.path().join("private"), logs.join("0.1_Player_bbbbb_last.log")).unwrap();
    let got = engine_logs(dir.path());
    assert_eq!(got.len(), 1, "{:?}", got.iter().map(|l| &l.name).collect::<Vec<_>>());
    assert_eq!((got[0].label, got[0].text.as_str()), ("mac", "from the mac client\n"));
}

#[test]
fn the_coredump_note_says_how_to_look_and_never_offers_a_core() {
    let none = coredump_text(Ok(String::new()));
    assert!(none.contains("no core dump") && none.contains("coredumpctl list cordial-run"), "{none}");
    let some = coredump_text(Ok(
        "Thu 2026-10-08 10:11:12 UTC 4242 1000 1000 SIGSEGV present /usr/bin/cordial-run 12.3M\n".into(),
    ));
    assert!(some.contains("1 core dump(s)") && some.contains("SIGSEGV") && some.contains("coredumpctl info"), "{some}");
    let missing = coredump_text(Err("coredumpctl did not run".into()));
    assert!(missing.contains("could not check") && missing.contains("coredumpctl list cordial-run"), "{missing}");
    assert!(some.contains("never carries one"));
}

fn sample() -> Inputs {
    Inputs {
        diagnostics: "Cordial   0.27.0 (0814e2d)\nRoblox    2.737.0.1 (fetched by Cordial)\n".into(),
        launcher: vec![LogFile {
            label: "launcher",
            name: "cordial-20261008T100000.log".into(),
            text: "2026-10-08T10:00:00.000+00:00   shell: starting Roblox on AliceMain\n\
                   2026-10-08T10:00:01.000+00:00   [cookies] roblox.com: saved 3 domain(s), 412 bytes to /home/alice/x\n\
                   2026-10-08T10:00:02.000+00:00 [cordial] key down keysym=0x61 text=\"hunter2\" keycode=Some(29)\n\
                   2026-10-08T10:00:03.000+00:00 launching roblox-player:1+launchmode:play+gameinfo:SYNTHETIC-NOT-A-TICKET+launchtime:1\n"
                .into(),
            cut: false,
        }],
        client: Some((
            vec![
                ".ROBLOSECURITY=super-secret-value; path=/".into(),
                "[FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:1, userid:1826805362, universeid:2,".into(),
            ],
            "/usr/bin/cordial-run --profile AliceMain --run 30".into(),
        )),
        health: vec!["10:00:30.000 [cordial] health: 1061 presents in 31s (34.2/s), 1061 total".into()],
        engine: vec![LogFile {
            label: "phone",
            name: "2.737.0.1_20261008T000000Z_Player_abcde_last.log".into(),
            text: "[FLog::Network] connected https://apis.roblox.com/x?token=abc123\nhi BlockyBuilder99 userid:1826805362 username:BlockyBuilder99\n"
                .into(),
            cut: false,
        }],
        coredump: coredump_text(Ok(String::new())),
        identity: identity(),
    }
}

#[test]
fn the_archive_lists_what_it_should_and_nothing_secret_survives_in_any_of_it() {
    let entries = entries(&sample());
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "README.txt",
            "diagnostics.txt",
            "launcher/cordial-20261008T100000.log",
            "client-output.log",
            "health.log",
            "engine/phone-2.737.0.1_20261008T000000Z_Player_abcde_last.log",
            "coredump.txt"
        ]
    );
    for entry in &entries {
        let text = String::from_utf8(entry.data.clone()).unwrap();
        for secret in [
            "super-secret-value",
            "SYNTHETIC-NOT-A-TICKET",
            "hunter2",
            "1826805362",
            "BlockyBuilder99",
            "abc123",
            "/home/alice",
            "AliceMain",
        ] {
            assert!(!text.contains(secret), "{secret:?} survived in {}:\n{text}", entry.name);
        }
    }
    let engine = String::from_utf8(entries[5].data.clone()).unwrap();
    assert!(engine.contains("<username-1>") && engine.contains("<user-id-1>"), "{engine}");
    let client = String::from_utf8(entries[3].data.clone()).unwrap();
    assert!(client.contains("<user-id-1>"), "the same account is the same placeholder in a different file: {client}");
    assert!(client.contains("--profile <profile>"), "{client}");
}

#[test]
fn the_zip_reads_back_with_the_same_files() {
    let entries = entries(&sample());
    let bytes = zip_bytes(&entries).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    assert_eq!(archive.len(), entries.len() + 1); // and the manifest
    let mut health = String::new();
    archive.by_name("health.log").unwrap().read_to_string(&mut health).unwrap();
    assert!(health.contains("[cordial] health: 1061 presents"));
}

#[test]
fn an_empty_session_still_makes_an_archive_that_says_why_it_is_thin() {
    let entries = entries(&Inputs { diagnostics: "Cordial   0.27.0\n".into(), ..Inputs::default() });
    let text = |n: &str| String::from_utf8(entries.iter().find(|e| e.name == n).unwrap().data.clone()).unwrap();
    assert!(text("client-output.log").contains("No client was started"));
    assert!(text("health.log").contains("No `[cordial] health:` line"));
    assert!(text("README.txt").contains("no Roblox engine log was found"));
}

#[test]
fn a_long_session_keeps_its_start_and_its_end() {
    let dir = std::env::temp_dir().join(format!("cordial-long-session-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cordial-20261222T000000.log");
    let filler = "x".repeat(99) + "\n";
    let long = format!("first\n{}last\n", filler.repeat(LOG_BYTES as usize / 100 + 10_000));

    std::fs::write(&path, "first\nlast\n").unwrap();
    assert_eq!(read_session(&path).unwrap(), "first\nlast\n");

    std::fs::write(&path, &long).unwrap();
    let one = read_session(&path).unwrap();

    // Rolled twice: the start is in its own file, the end is short.
    std::fs::write(path.with_extension("log.start"), "first\n").unwrap();
    std::fs::write(path.with_extension("log.1"), &long[6..]).unwrap();
    std::fs::write(&path, "newest\n").unwrap();
    let rolled = read_session(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(one.starts_with("first\n") && one.ends_with("last\n") && one.contains("left out"));
    assert!(rolled.starts_with("first\n(the middle") && rolled.ends_with("last\nnewest\n"));
    for text in [one, rolled] {
        assert!(text.len() as u64 <= LOG_BYTES + START_BYTES + 100, "{}", text.len());
    }
}

#[test]
fn an_unanswered_java_call_reaches_the_report_whole() {
    // The names are the report. A method called after a cookie or a token is
    // still a method, and the redactor reads `key=value` in these lines.
    let redactor = Redactor::new(Identity::default());
    for member in
        ["Method=`syncCookiesFromEngine`, Signature=`()V`", "StaticField=`TOKEN`, Signature=`Ljava/lang/String;`"]
    {
        let line = format!(
            "2026-12-21T19:26:29.052-05:00  INFO unanswered: Constructed Unresolved symbol, Class=`android/os/Build`, {member}"
        );
        assert_eq!(redactor.redact_line(&line), line);
    }
}

/// Rewrite a saved archive the way somebody editing it by hand would.
fn rezip(zip: &[u8], change: impl Fn(&str, String) -> Option<String>, add: Option<&str>) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).unwrap();
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).unwrap();
        let name = file.name().unwrap().into_owned();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut file, &mut text).unwrap();
        if let Some(text) = change(&name, text) {
            writer.start_file(name.as_str(), options).unwrap();
            std::io::Write::write_all(&mut writer, text.as_bytes()).unwrap();
        }
    }
    if let Some(name) = add {
        writer.start_file(name, options).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn the_manifest_tells_an_edit_an_addition_and_a_removal_apart() {
    let entry = |name: &str, data: &str| Entry { name: name.into(), data: data.into() };
    let zip = zip_bytes(&[entry("a.txt", "one\n"), entry("engine/b.log", "two\n")]).unwrap();
    let states = |zip: &[u8]| {
        let found = verify(zip).unwrap().unwrap();
        found.iter().map(|(n, s)| format!("{n} {s}")).collect::<Vec<_>>()
    };
    let keep = |_: &str, text: String| Some(text);

    assert_eq!(states(&zip), ["a.txt OK", "engine/b.log OK"]);
    assert_eq!(states(&rezip(&zip, keep, None)), ["a.txt OK", "engine/b.log OK"]);
    let edited = rezip(&zip, |n, t| Some(if n == "a.txt" { "1ne\n".into() } else { t }), None);
    assert_eq!(states(&edited), ["a.txt changed", "engine/b.log OK"]);
    assert_eq!(states(&rezip(&zip, keep, Some("c.txt"))), ["a.txt OK", "engine/b.log OK", "c.txt added"]);
    let removed = rezip(&zip, |n, t| (n != "a.txt").then_some(t), None);
    assert_eq!(states(&removed), ["engine/b.log OK", "a.txt missing"]);
    // A file taken out of the archive and out of the list still shows.
    let trimmed = rezip(
        &zip,
        |n, t| match n {
            "a.txt" => None,
            "manifest.txt" => Some(t.lines().filter(|l| !l.ends_with("a.txt")).map(|l| format!("{l}\n")).collect()),
            _ => Some(t),
        },
        None,
    );
    assert_eq!(states(&trimmed), ["manifest.txt changed", "engine/b.log OK"]);
    assert_eq!(verify(&rezip(&zip, |n, t| (n != "manifest.txt").then_some(t), None)).unwrap(), None);
}

#[test]
fn a_share_links_code_is_cut_from_the_engines_own_warning() {
    // The shape Roblox 2.751 prints for every link it is given.
    let line = "06:46:18.175Z,51.1,95b5b440,6,Warning [FLog::Warning] DLIC seedless detect (seed_absent, admitted): \
                roblox://navigation/share_links?code=0123456789abcdef&type=Server";
    let shown = redactor().redact_line(line);
    assert!(!shown.contains("0123456789abcdef"), "{shown}");
}
