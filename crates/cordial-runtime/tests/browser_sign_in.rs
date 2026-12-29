//! A login kept from the browser (ADR-089) is written by the launcher and read by
//! the client, which shares no code for the two formats. This reads what the one
//! wrote with the other's own reader.

#![allow(unsafe_code)] // Tests set the environment, see ADR-036.

use cordial_host_core::secrets::{sign_in, signed_out, Login, Store};
use cordial_runtime::{cookies, identity, webview};

/// One test, because the client settles on a store once for the whole process.
#[test]
fn the_client_reads_back_the_login_the_launcher_kept() {
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_SECRET_STORE", "file") };
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("browser-sign-in");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cookies"), "# header\n.roblox.com\tRBXEventTrackerV2=CreateDate=1 2&id=3\n").unwrap();
    // The first characters are Roblox's own, and `|` is the odd one among them.
    let session = "_|WARNING:-FAKE.|_NOT-A-SESSION";
    let login = Login {
        session: session.into(),
        user_id: 34,
        username: "fake_name".into(),
        display_name: "Fake \"Näme\"".into(),
    };
    assert!(signed_out(Store::File, &dir));
    sign_in(Store::File, &dir, &login).unwrap();
    assert!(!signed_out(Store::File, &dir));

    let jars = cookies::load(&dir);
    let jars: Vec<_> = jars.iter().map(|(host, jar)| (host.as_str(), jar.expose())).collect();
    let jar = format!("RBXEventTrackerV2=CreateDate=1 2&id=3; .ROBLOSECURITY={session}");
    assert_eq!(jars, [(".roblox.com", jar.as_str())]);

    let id = identity::load(&dir).expect("the client must know who is signed in");
    assert_eq!((id.user_id(), id.username(), id.display_name()), (34, "fake_name", "Fake \"Näme\""));
    // Not said by Roblox, so not claimed. The client learns it at its first launch.
    assert_eq!((id.country_code(), id.membership_type(), id.has_subscription()), ("", 0, false));

    let (for_web, device) = webview::roblox_cookies(&dir);
    assert_eq!(for_web.as_deref(), Some(session), "a web window is signed in as well");
    assert_eq!(device.len(), 1);
}
