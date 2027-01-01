//! The binary against a stand-in `rosemary`: a signal has to end what the
//! client left behind and save the game, not only this process, and leave a
//! browser the game opened alone. A failed start has to say how far it got.

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

/// Not a test: what the copy of this binary named `rosemary` runs below.
#[test]
#[ignore = "the stand-in for the server"]
fn stand_in_server() {
    std::thread::sleep(std::time::Duration::from_secs(60));
}

#[test]
fn a_signal_sweeps_the_prefix_and_saves_the_game() {
    // The second is the program's name in the Nix package.
    for server_name in ["rosemary", ".rosemary-wrapped"] {
        a_signal_ends(server_name);
    }
}

#[test]
fn a_failed_start_says_how_far_it_got() {
    let dir = std::env::temp_dir().join(format!("cordial-rose-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fake = dir.join("rosemary");
    let run = |script: &str| {
        std::fs::write(&fake, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_cordial-rosemary"))
            .arg("--app")
            .arg(&dir)
            .arg("--profile-dir")
            .arg(&dir)
            .arg("--session-dir")
            .arg(dir.join("session"))
            .env(cordial_rosemary::ROSEMARY_ENV, &fake)
            .env("CORDIAL_GAMEMODE", "0")
            .env_remove("CORDIAL_DEV_CONTROL")
            .env_remove("CORDIAL_LOG")
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let silent = run("exit 1");
    let spoke = run("echo one; echo two >&2; exit 1");
    let killed = run("kill -SEGV $$");
    let fine = run("exit 0");
    std::fs::remove_dir_all(&dir).unwrap();

    let says = |(code, err): &(Option<i32>, String), what: &str| {
        assert!(*code == Some(1) && err.contains("WARN launch: Rosemary ended after ") && err.contains(what), "{err}");
    };
    says(&silent, "with exit status: 1: it printed nothing");
    says(&spoke, "with exit status: 1: it printed 2 line(s) and joined no game");
    says(&killed, "with signal: 11 (SIGSEGV)");
    assert!(fine.0 == Some(0) && !fine.1.contains("Rosemary ended"), "{}", fine.1);
}

fn a_signal_ends(server_name: &str) {
    let dir = std::env::temp_dir().join(format!("cordial-rose-stop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fake = dir.join("rosemary");
    // The server is not the child this process knows about: only the sweep finds
    // it. The `sleep` stands for the browser, holding the same pipes open.
    let server = dir.join("server");
    std::fs::create_dir(&server).unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), server.join(server_name)).unwrap();
    std::fs::write(
        &fake,
        format!(
            r#"#!/bin/sh
d=$(dirname "$0")
"$d/server/{server_name}" --ignored --exact stand_in_server >/dev/null &
echo $! > "$d/server.pid"
sleep 60 &
echo $! > "$d/browser.pid"
echo '[FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:1818, userid:1, universeid:13058, '
exec sleep 60
"#
        ),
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
    // A zombie has no command line, so an unreaped one does not count.
    let alive = |name: &str| {
        let pid = std::fs::read_to_string(dir.join(name)).unwrap();
        let alive = std::fs::read(format!("/proc/{}/cmdline", pid.trim())).is_ok_and(|line| !line.is_empty());
        let _ = Command::new("kill").arg("-KILL").arg(pid.trim()).stderr(Stdio::null()).status();
        alive
    };
    let (server, browser) = (alive("server.pid"), alive("browser.pid"));
    let games = cordial_host_core::play_history::load(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(!server, "{server_name} is still on the prefix");
    assert!(browser, "the browser was killed with the game");
    assert!(status.success(), "a requested stop is not a crash: {status}");
    assert_eq!(games.iter().map(|game| game.universe).collect::<Vec<_>>(), [13058]);
}
