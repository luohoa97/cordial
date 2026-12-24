//! The binary against a stand-in `rosemary`: a signal has to end what the
//! client left behind and save the game, not only this process.

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

#[test]
fn a_signal_sweeps_the_prefix_and_saves_the_game() {
    let dir = std::env::temp_dir().join(format!("cordial-rose-stop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fake = dir.join("rosemary");
    // The background `sleep` stands for the server, which is not the child this
    // process knows about and only the sweep finds.
    std::fs::write(
        &fake,
        "#!/bin/sh\nsleep 60 &\necho '[FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:1818, userid:1, universeid:13058, '\nexec sleep 60\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();

    let prefix = dir.join("prefix");
    let mut runtime = Command::new(env!("CARGO_BIN_EXE_cordial-rosemary"))
        .arg("--app")
        .arg(&dir)
        .arg("--profile-dir")
        .arg(&dir)
        .arg("--session-dir")
        .arg(dir.join("session"))
        .arg("--prefix")
        .arg(&prefix)
        .env(cordial_rosemary::ROSEMARY_ENV, &fake)
        .env("CORDIAL_GAMEMODE", "0")
        .env_remove("CORDIAL_DEV_CONTROL")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // The join line back means the client is up, so the handler is in place.
    let mut said = BufReader::new(runtime.stdout.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    assert!(line.contains("universeid:13058"), "{line:?}");

    Command::new("kill").arg("-TERM").arg(runtime.id().to_string()).status().unwrap();
    let status = runtime.wait().unwrap();
    let left = cordial_rosemary::stragglers(&prefix);
    cordial_rosemary::sweep(&prefix);
    let games = cordial_host_core::play_history::load(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(left.is_empty(), "still on the prefix: {left:?}");
    assert!(status.success(), "a requested stop is not a crash: {status}");
    assert_eq!(games.iter().map(|game| game.universe).collect::<Vec<_>>(), [13058]);
}
